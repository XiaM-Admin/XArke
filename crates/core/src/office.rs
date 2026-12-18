//! Office previews: the text and pictures of `.docx` documents, the cells, styles, merged
//! ranges and pictures of `.xlsx` sheets, and the slides and pictures of `.pptx` presentations,
//! read straight from the package (a zip of XML parts). Old spreadsheet formats (`.xls`,
//! `.xlsb`, `.ods`) are read for cell values and sheet names with `calamine`.
//!
//! Only what a preview needs is read, and every part is decompressed up to a cap, so a zip bomb
//! or a huge part ends in a truncated preview instead of unbounded memory or time. XML is read
//! with a streaming parser that never expands DTD entities. Legacy Office files (`.doc`, `.ppt`)
//! aren't read. A password-protected OOXML file is an OLE compound file wrapping the encrypted
//! package, reported as [`OfficeError::Protected`].

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::Arc;

use quick_xml::events::{BytesRef, BytesStart, Event};
use quick_xml::{Reader, XmlVersion};

/// Largest file previewed.
pub const MAX_FILE: u64 = 50 * 1024 * 1024;
/// Decompressed bytes read from a main part (document body, sheet, shared strings).
const MAX_PART: u64 = 4 * 1024 * 1024;
/// Decompressed bytes read from relationship, workbook and presentation parts.
const MAX_META: u64 = 1024 * 1024;
/// Decompressed bytes read from style parts.
const MAX_STYLES: u64 = 2 * 1024 * 1024;
/// Decompressed bytes read from one slide.
const MAX_SLIDE: u64 = 1024 * 1024;
/// Decompressed bytes read from all slides together.
const MAX_SLIDES_TOTAL: u64 = 16 * 1024 * 1024;
/// Largest embedded thumbnail read.
const MAX_THUMBNAIL: u64 = 4 * 1024 * 1024;
/// Largest embedded picture read.
const MAX_PICTURE: u64 = 8 * 1024 * 1024;
/// Decompressed bytes read from all embedded pictures of one document/sheet/presentation.
const MAX_PICTURES_TOTAL: u64 = 24 * 1024 * 1024;
/// Most embedded pictures kept from one document/sheet/presentation.
const MAX_PICTURES: usize = 96;
/// Decompressed bytes read from a drawing part.
const MAX_DRAWING: u64 = 2 * 1024 * 1024;
/// Most merged ranges kept from one sheet.
const MAX_MERGES: usize = 4096;
/// More parts than this isn't an Office document worth listing.
const MAX_PARTS: usize = 50_000;
/// Blocks kept from a document.
pub const MAX_BLOCKS: usize = 800;
/// Characters of text kept from a document.
const MAX_TEXT: usize = 200_000;
/// Rows kept from a document table.
const MAX_TABLE_ROWS: usize = 300;
/// Characters kept per table or sheet cell.
const MAX_CELL: usize = 500;
/// Rows of a sheet shown.
pub const SHEET_ROWS: u32 = 200;
/// Columns of a sheet shown.
pub const SHEET_COLS: u32 = 40;
/// Slides read from a presentation.
pub const MAX_SLIDES: usize = 300;
/// Text lines kept per slide.
const MAX_SLIDE_LINES: usize = 60;
/// Signature of an OLE compound file (old binary formats and encrypted OOXML).
const OLE_MAGIC: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];

/// Kind of Office file, by extension.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OfficeKind {
    /// Word document (`.docx`, `.docm`, `.dotx`, `.dotm`)
    Document,
    /// Excel workbook (`.xlsx`, `.xlsm`, `.xltx`, `.xltm`)
    Workbook,
    /// PowerPoint presentation (`.pptx`, `.pptm`, `.ppsx`, `.ppsm`, `.potx`, `.potm`)
    Presentation,
    /// Old spreadsheet formats (`.xls`, `.xlsb`, `.ods`), read for cell values and sheet names
    LegacyWorkbook,
}

/// The Office kind of a file name. `.doc` and `.ppt` are not included.
pub fn office_kind(name: &str) -> Option<OfficeKind> {
    let (_, ext) = name.rsplit_once('.')?;
    match ext.to_ascii_lowercase().as_str() {
        "docx" | "docm" | "dotx" | "dotm" => Some(OfficeKind::Document),
        "xlsx" | "xlsm" | "xltx" | "xltm" => Some(OfficeKind::Workbook),
        "pptx" | "pptm" | "ppsx" | "ppsm" | "potx" | "potm" => Some(OfficeKind::Presentation),
        "xls" | "xlsb" | "ods" => Some(OfficeKind::LegacyWorkbook),
        _ => None,
    }
}

/// Why an Office file can't be previewed.
#[derive(Debug, thiserror::Error)]
pub enum OfficeError {
    /// Larger than [`MAX_FILE`].
    #[error("the file is too large to preview")]
    TooLarge,
    /// An encrypted package (an OLE compound file instead of a zip).
    #[error("the document is password-protected")]
    Protected,
    /// Not a zip, a required part is missing, or its XML is broken.
    #[error("not a readable Office Open XML package")]
    Malformed,
    /// Reading the file failed.
    #[error("can't read the file: {0}")]
    Io(#[from] io::Error),
}

// ───────────────────────── Package ─────────────────────────

/// A part's decompressed bytes, and whether the cap cut it short.
struct Part {
    bytes: Vec<u8>,
    truncated: bool,
}

/// A relationship from one part to another.
struct Rel {
    id: String,
    kind: String,
    /// Absolute part name (no leading slash)
    target: String,
}

struct Package<R: Read + Seek> {
    zip: zip::ZipArchive<R>,
}

impl<R: Read + Seek> Package<R> {
    fn open(mut reader: R) -> Result<Self, OfficeError> {
        let len = reader.seek(SeekFrom::End(0))?;
        if len > MAX_FILE {
            return Err(OfficeError::TooLarge);
        }
        reader.seek(SeekFrom::Start(0))?;
        let mut magic = [0_u8; 8];
        let mut got = 0;
        while got < magic.len() {
            match reader.read(&mut magic[got..])? {
                0 => break,
                n => got += n,
            }
        }
        if got == magic.len() && magic == OLE_MAGIC {
            return Err(OfficeError::Protected);
        }
        reader.seek(SeekFrom::Start(0))?;
        let zip = zip::ZipArchive::new(reader).map_err(|e| {
            log::debug!("office: not a readable zip: {e}");
            OfficeError::Malformed
        })?;
        if zip.len() > MAX_PARTS {
            return Err(OfficeError::Malformed);
        }
        Ok(Self { zip })
    }

    /// Index of a part (OPC part names compare case-insensitively).
    fn find(&self, name: &str) -> Option<usize> {
        self.zip.index_for_name(name).or_else(|| {
            self.zip
                .file_names()
                .position(|n| n.is_ok_and(|n| n.eq_ignore_ascii_case(name)))
        })
    }

    /// A part decompressed up to `cap` bytes, or `None` if the package doesn't have it.
    fn read(&mut self, name: &str, cap: u64) -> Result<Option<Part>, OfficeError> {
        let Some(ix) = self.find(name) else {
            return Ok(None);
        };
        let file = self.zip.by_index(ix).map_err(|e| {
            log::debug!("office: part {ix} unreadable: {e}");
            OfficeError::Malformed
        })?;
        let mut bytes = Vec::new();
        file.take(cap + 1).read_to_end(&mut bytes).map_err(|e| {
            log::debug!("office: part {ix} unreadable: {e}");
            OfficeError::Malformed
        })?;
        let truncated = bytes.len() as u64 > cap;
        bytes.truncate(usize::try_from(cap).unwrap_or(usize::MAX));
        Ok(Some(Part { bytes, truncated }))
    }

    /// Relationships of `part` ("" for the package's own).
    fn rels(&mut self, part: &str) -> Result<Vec<Rel>, OfficeError> {
        let (dir, file) = part.rsplit_once('/').unwrap_or(("", part));
        let name = if dir.is_empty() {
            format!("_rels/{file}.rels")
        } else {
            format!("{dir}/_rels/{file}.rels")
        };
        let Some(xml) = self.read(&name, MAX_META)? else {
            return Ok(Vec::new());
        };
        let mut rels = Vec::new();
        let mut reader = Xml::new(&xml);
        while let Some(event) = reader.next()? {
            let (Event::Start(e) | Event::Empty(e)) = event else {
                continue;
            };
            if e.local_name().as_ref() != "Relationship"
                || attr(&e, "TargetMode").is_some_and(|m| m.eq_ignore_ascii_case("external"))
            {
                continue;
            }
            if let (Some(id), Some(target)) = (attr(&e, "Id"), attr(&e, "Target")) {
                rels.push(Rel {
                    id,
                    kind: attr(&e, "Type").unwrap_or_default(),
                    target: resolve(dir, &target),
                });
            }
        }
        Ok(rels)
    }

    /// The main part (`officeDocument` relationship of the package), or `default`.
    fn main_part(&mut self, default: &str) -> Result<String, OfficeError> {
        let rels = self.rels("")?;
        Ok(rel_of(&rels, "/officeDocument").unwrap_or_else(|| default.to_owned()))
    }
}

/// Target of the first relationship whose type ends with `suffix`.
fn rel_of(rels: &[Rel], suffix: &str) -> Option<String> {
    rels.iter()
        .find(|r| r.kind.ends_with(suffix))
        .map(|r| r.target.clone())
}

/// A relationship target as an absolute part name (`..` resolved, no leading slash).
fn resolve(dir: &str, target: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    let joined;
    let path = if let Some(abs) = target.strip_prefix('/') {
        abs
    } else {
        joined = if dir.is_empty() {
            target.to_owned()
        } else {
            format!("{dir}/{target}")
        };
        &joined
    };
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            seg => parts.push(seg),
        }
    }
    parts.join("/")
}

/// Streaming XML events from a part. A syntax or UTF-8 error in a part the cap cut short is just
/// the cut (which may split a character), so it ends the part; in a complete part it's
/// [`OfficeError::Malformed`].
struct Xml<'a> {
    reader: Reader<&'a [u8]>,
    truncated: bool,
}

impl<'a> Xml<'a> {
    fn new(part: &'a Part) -> Self {
        let bytes = part
            .bytes
            .strip_prefix(&[0xEF, 0xBB, 0xBF])
            .unwrap_or(&part.bytes);
        Self {
            reader: Reader::from_reader(bytes),
            truncated: part.truncated,
        }
    }

    fn next(&mut self) -> Result<Option<Event<'a>>, OfficeError> {
        match self.reader.read_event() {
            Ok(Event::Eof) => Ok(None),
            Ok(event) => Ok(Some(event)),
            Err(_) if self.truncated => Ok(None),
            Err(_) => Err(OfficeError::Malformed),
        }
    }
}

/// An attribute by local name (the prefix is ignored), unescaped.
fn attr(e: &BytesStart, name: &str) -> Option<String> {
    let mut attrs = e.attributes();
    attrs.with_checks(false);
    attrs
        .flatten()
        .find(|a| a.key.local_name().as_ref() == name)
        .and_then(|a| {
            a.normalized_value(XmlVersion::Implicit1_0)
                .ok()
                .map(Cow::into_owned)
        })
}

/// A WordprocessingML toggle (`<w:b/>`, `<w:b w:val="0"/>`).
fn toggle(e: &BytesStart) -> bool {
    attr(e, "val").is_none_or(|v| !matches!(v.as_str(), "0" | "false" | "off" | "none"))
}

/// The character a reference (`&amp;`, `&#x41;`) stands for; unknown entities are dropped.
fn ref_char(r: &BytesRef) -> Option<char> {
    if let Ok(Some(c)) = r.resolve_char_ref() {
        return Some(c);
    }
    match &**r {
        "lt" => Some('<'),
        "gt" => Some('>'),
        "amp" => Some('&'),
        "apos" => Some('\''),
        "quot" => Some('"'),
        _ => None,
    }
}

/// Text of a text or reference event, if it is one.
fn event_text(event: &Event) -> Option<String> {
    match event {
        Event::Text(t) => Some(t.xml10_content().into_owned()),
        Event::CData(t) => Some((**t).to_owned()),
        Event::GeneralRef(r) => ref_char(r).map(String::from),
        _ => None,
    }
}

/// Appends up to `max` characters in total.
fn push_capped(out: &mut String, text: &str, max: usize) {
    let have = out.chars().count();
    if have < max {
        out.extend(text.chars().take(max - have));
    }
}

// ───────────────────────── Pictures ─────────────────────────

/// Format of an embedded picture, from its part name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PictureFormat {
    /// PNG
    Png,
    /// JPEG
    Jpeg,
    /// GIF
    Gif,
    /// BMP
    Bmp,
    /// WebP
    Webp,
    /// TIFF
    Tiff,
    /// ICO
    Ico,
    /// Windows Metafile (not decoded by the preview; shown as a placeholder)
    Emf,
    /// Windows Metafile (not decoded by the preview; shown as a placeholder)
    Wmf,
    /// SVG
    Svg,
    /// Another or unknown format
    Other,
}

impl PictureFormat {
    fn from_path(path: &str) -> Self {
        let ext = path
            .rsplit_once('.')
            .map(|(_, e)| e.to_ascii_lowercase())
            .unwrap_or_default();
        match ext.as_str() {
            "png" => Self::Png,
            "jpg" | "jpeg" | "jpe" | "jfif" => Self::Jpeg,
            "gif" => Self::Gif,
            "bmp" | "dib" => Self::Bmp,
            "webp" => Self::Webp,
            "tif" | "tiff" => Self::Tiff,
            "ico" => Self::Ico,
            "emf" => Self::Emf,
            "wmf" | "emz" => Self::Wmf,
            "svg" => Self::Svg,
            _ => Self::Other,
        }
    }

    /// Short uppercase label, e.g. `"PNG"` or `"EMF"`.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Png => "PNG",
            Self::Jpeg => "JPEG",
            Self::Gif => "GIF",
            Self::Bmp => "BMP",
            Self::Webp => "WebP",
            Self::Tiff => "TIFF",
            Self::Ico => "ICO",
            Self::Emf => "EMF",
            Self::Wmf => "WMF",
            Self::Svg => "SVG",
            Self::Other => "IMG",
        }
    }
}

/// An embedded picture's bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Picture {
    /// The image file's bytes (capped)
    pub data: Arc<Vec<u8>>,
    /// Its format
    pub format: PictureFormat,
}

/// Reads image parts once each, within a count and byte budget.
struct ImageLoader {
    cache: HashMap<String, Picture>,
    budget: u64,
    count: usize,
}

impl ImageLoader {
    fn new() -> Self {
        Self {
            cache: HashMap::new(),
            budget: MAX_PICTURES_TOTAL,
            count: 0,
        }
    }

    fn load<R: Read + Seek>(&mut self, pkg: &mut Package<R>, target: &str) -> Option<Picture> {
        if let Some(pic) = self.cache.get(target) {
            return Some(pic.clone());
        }
        if self.count >= MAX_PICTURES || self.budget == 0 {
            return None;
        }
        let cap = MAX_PICTURE.min(self.budget);
        let part = pkg.read(target, cap).ok()??;
        if part.truncated || part.bytes.is_empty() {
            return None;
        }
        self.budget = self.budget.saturating_sub(part.bytes.len() as u64);
        self.count += 1;
        let pic = Picture {
            data: Arc::new(part.bytes),
            format: PictureFormat::from_path(target),
        };
        self.cache.insert(target.to_owned(), pic.clone());
        Some(pic)
    }
}

/// Image relationships of a part, by relationship id.
fn image_map<R: Read + Seek>(
    pkg: &mut Package<R>,
    rels: &[Rel],
    loader: &mut ImageLoader,
) -> HashMap<String, Picture> {
    let mut map = HashMap::new();
    for rel in rels {
        if !rel.kind.ends_with("/image") {
            continue;
        }
        if let Some(pic) = loader.load(pkg, &rel.target) {
            map.insert(rel.id.clone(), pic);
        }
    }
    map
}

// ───────────────────────── Documents ─────────────────────────

/// A run of text with one formatting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    /// The text (line breaks as `\n`, tabs as spaces)
    pub text: String,
    /// Bold
    pub bold: bool,
    /// Italic
    pub italic: bool,
}

/// A block of a document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Block {
    /// A heading, level 1 (title, Heading 1) and deeper
    Heading {
        /// 1-based level
        level: u8,
        /// The text
        spans: Vec<Span>,
    },
    /// A paragraph; empty for a blank line
    Paragraph(Vec<Span>),
    /// A bulleted or numbered list item (both shown as bullets)
    ListItem {
        /// Nesting depth, 0 for the outermost
        depth: u8,
        /// The text
        spans: Vec<Span>,
    },
    /// A table: rows of cell texts
    Table(Vec<Vec<String>>),
    /// An explicit page break
    PageBreak,
    /// A drawing without a renderable picture (or an unreachable image)
    Image,
    /// An embedded picture
    Picture(Picture),
}

/// What a document preview shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Document {
    /// The blocks in order
    pub blocks: Vec<Block>,
    /// The body was longer than the preview reads
    pub truncated: bool,
}

/// What a paragraph style contributes.
#[derive(Clone, Debug, Default)]
struct ParaStyle {
    heading: Option<u8>,
    list: Option<bool>,
    based_on: Option<String>,
}

/// Heading level from a style name ("heading 2", "Title").
fn heading_from_name(name: &str) -> Option<u8> {
    let name = name.trim().to_ascii_lowercase();
    if name == "title" {
        return Some(1);
    }
    let rest = name.strip_prefix("heading")?.trim_start();
    rest.parse::<u8>().ok().filter(|l| (1..=9).contains(l))
}

/// Paragraph styles from `styles.xml` by style id.
fn parse_styles(part: &Part) -> Result<HashMap<String, ParaStyle>, OfficeError> {
    let mut styles = HashMap::new();
    let mut current: Option<(String, ParaStyle)> = None;
    let mut in_numpr = false;
    let mut xml = Xml::new(part);
    while let Some(event) = xml.next()? {
        match &event {
            Event::Start(e) | Event::Empty(e) => {
                let empty = matches!(event, Event::Empty(_));
                let name = e.local_name();
                match name.as_ref() {
                    "style" => {
                        let paragraph = attr(e, "type").is_none_or(|t| t == "paragraph");
                        current = attr(e, "styleId")
                            .filter(|_| paragraph)
                            .map(|id| (id, ParaStyle::default()));
                    }
                    "name" => {
                        if let Some((_, style)) = current.as_mut()
                            && let Some(level) = attr(e, "val").and_then(|n| heading_from_name(&n))
                        {
                            style.heading = Some(level);
                        }
                    }
                    "basedOn" => {
                        if let Some((_, style)) = current.as_mut() {
                            style.based_on = attr(e, "val");
                        }
                    }
                    "outlineLvl" => {
                        if let Some((_, style)) = current.as_mut()
                            && let Some(level) = outline_level(e)
                        {
                            style.heading.get_or_insert(level);
                        }
                    }
                    "numPr" => {
                        in_numpr = !empty;
                        if let Some((_, style)) = current.as_mut() {
                            style.list = Some(true);
                        }
                    }
                    "numId" if in_numpr => {
                        if let Some((_, style)) = current.as_mut()
                            && attr(e, "val").as_deref() == Some("0")
                        {
                            style.list = Some(false);
                        }
                    }
                    _ => {}
                }
            }
            Event::End(e) => match e.local_name().as_ref() {
                "style" => {
                    if let Some((id, style)) = current.take() {
                        styles.insert(id, style);
                    }
                }
                "numPr" => in_numpr = false,
                _ => {}
            },
            _ => {}
        }
    }
    Ok(styles)
}

/// `<w:outlineLvl w:val="0"/>` as a 1-based heading level (9 is body text).
fn outline_level(e: &BytesStart) -> Option<u8> {
    attr(e, "val")?
        .parse::<u8>()
        .ok()
        .filter(|&v| v < 9)
        .map(|v| v + 1)
}

/// Heading level and list flag of a style, following `basedOn`.
fn style_info(styles: &HashMap<String, ParaStyle>, id: &str) -> (Option<u8>, bool) {
    let mut heading = None;
    let mut list = None;
    let mut next = Some(id.to_owned());
    for _ in 0..8 {
        let Some(id) = next.take() else { break };
        let Some(style) = styles.get(&id) else {
            // No styles part: the built-in ids ("Heading1", "Title") still say enough.
            heading = heading.or_else(|| heading_from_name(&id));
            break;
        };
        heading = heading.or(style.heading);
        list = list.or(style.list);
        next.clone_from(&style.based_on);
    }
    (heading, list.unwrap_or(false))
}

#[derive(Default)]
struct Para {
    spans: Vec<Span>,
    style: Option<String>,
    outline: Option<u8>,
    list: Option<u8>,
    no_list: bool,
    image: bool,
    image_ids: Vec<String>,
    break_before: bool,
}

#[derive(Default)]
struct TableBuild {
    rows: Vec<Vec<String>>,
    row: Option<Vec<String>>,
    cell: Option<String>,
}

#[allow(
    clippy::struct_excessive_bools,
    reason = "The flags track where the reader is (inside pPr, rPr, numPr, w:t) and the run's toggles"
)]
struct DocParser<'s> {
    styles: &'s HashMap<String, ParaStyle>,
    images: &'s HashMap<String, Picture>,
    blocks: Vec<Block>,
    text_len: usize,
    full: bool,
    para: Option<Para>,
    tables: Vec<TableBuild>,
    in_ppr: bool,
    in_rpr: bool,
    in_numpr: bool,
    in_t: bool,
    bold: bool,
    italic: bool,
    /// Depth inside a subtree being skipped (drawings, fallbacks, section properties)
    skip: usize,
}

impl DocParser<'_> {
    fn start(&mut self, e: &BytesStart, empty: bool) {
        let name = e.local_name();
        match name.as_ref() {
            "p" => {
                self.para = Some(Para::default());
                self.in_ppr = false;
            }
            "pPr" => self.in_ppr = !empty,
            "pStyle" if self.in_ppr => {
                if let Some(para) = self.para.as_mut() {
                    para.style = attr(e, "val");
                }
            }
            "outlineLvl" if self.in_ppr => {
                if let Some(para) = self.para.as_mut() {
                    para.outline = outline_level(e);
                }
            }
            "numPr" if self.in_ppr => {
                self.in_numpr = !empty;
                if let Some(para) = self.para.as_mut() {
                    para.list.get_or_insert(0);
                }
            }
            "ilvl" if self.in_numpr => {
                if let Some(para) = self.para.as_mut() {
                    let level = attr(e, "val").and_then(|v| v.parse::<u8>().ok());
                    para.list = Some(level.unwrap_or(0).min(8));
                }
            }
            "numId" if self.in_numpr => {
                if let Some(para) = self.para.as_mut()
                    && attr(e, "val").as_deref() == Some("0")
                {
                    para.no_list = true;
                }
            }
            "pageBreakBefore" if self.in_ppr => {
                if let Some(para) = self.para.as_mut() {
                    para.break_before = toggle(e);
                }
            }
            "rPr" => self.in_rpr = !empty,
            "r" => {
                self.bold = false;
                self.italic = false;
            }
            "b" if self.in_rpr && !self.in_ppr => self.bold = toggle(e),
            "i" if self.in_rpr && !self.in_ppr => self.italic = toggle(e),
            "t" if !self.in_ppr => self.in_t = !empty,
            "tab" | "ptab" if !self.in_ppr => self.push_text("    "),
            "br" if !self.in_ppr => {
                if attr(e, "type").as_deref() == Some("page") {
                    self.page_break();
                } else {
                    self.push_text("\n");
                }
            }
            "cr" if !self.in_ppr => self.push_text("\n"),
            "noBreakHyphen" => self.push_text("-"),
            "drawing" | "pict" | "object" => {
                if let Some(para) = self.para.as_mut() {
                    para.image = true;
                }
                if !empty {
                    self.skip = 1;
                }
            }
            "Fallback" | "sectPr" | "txbxContent" if !empty => self.skip = 1,
            "tbl" => self.tables.push(TableBuild::default()),
            "tr" => {
                if let Some(table) = self.tables.last_mut() {
                    table.row = Some(Vec::new());
                }
            }
            "tc" => {
                if let Some(table) = self.tables.last_mut() {
                    table.cell = Some(String::new());
                }
            }
            _ => {}
        }
    }

    fn end(&mut self, name: &str) {
        match name {
            "pPr" => self.in_ppr = false,
            "rPr" => self.in_rpr = false,
            "numPr" => self.in_numpr = false,
            "t" => self.in_t = false,
            "p" => self.finish_para(),
            "tc" => {
                if let Some(table) = self.tables.last_mut()
                    && let Some(cell) = table.cell.take()
                {
                    table.row.get_or_insert_default().push(cell);
                }
            }
            "tr" => {
                if let Some(table) = self.tables.last_mut()
                    && let Some(row) = table.row.take()
                {
                    if table.rows.len() < MAX_TABLE_ROWS {
                        table.rows.push(row);
                    } else {
                        self.full = true;
                    }
                }
            }
            "tbl" => {
                let Some(table) = self.tables.pop() else {
                    return;
                };
                if let Some(outer) = self.tables.last_mut() {
                    // A table in a cell: its text goes into the outer cell.
                    let text: Vec<String> = table.rows.iter().map(|r| r.join(" ")).collect();
                    let cell = outer.cell.get_or_insert_default();
                    if !cell.is_empty() {
                        cell.push('\n');
                    }
                    push_capped(cell, &text.join("\n"), MAX_CELL);
                } else if !table.rows.is_empty() {
                    self.push(Block::Table(table.rows));
                }
            }
            _ => {}
        }
    }

    fn push(&mut self, block: Block) {
        if self.blocks.len() >= MAX_BLOCKS {
            self.full = true;
        } else {
            self.blocks.push(block);
        }
    }

    /// Records an image relationship referenced inside a drawing being skipped.
    fn note_image(&mut self, id: String) {
        if let Some(para) = self.para.as_mut() {
            para.image = true;
            if !para.image_ids.contains(&id) {
                para.image_ids.push(id);
            }
        }
    }

    fn push_text(&mut self, text: &str) {
        let Some(para) = self.para.as_mut() else {
            return;
        };
        self.text_len += text.len();
        if self.text_len > MAX_TEXT {
            self.full = true;
            return;
        }
        let (bold, italic) = (self.bold, self.italic);
        match para.spans.last_mut() {
            Some(last) if last.bold == bold && last.italic == italic => last.text.push_str(text),
            _ => para.spans.push(Span {
                text: text.to_owned(),
                bold,
                italic,
            }),
        }
    }

    /// `<w:br w:type="page"/>`: the text so far becomes its own block, then the break.
    fn page_break(&mut self) {
        if !self.tables.is_empty() {
            return;
        }
        let Some(para) = self.para.as_mut() else {
            return;
        };
        let spans = std::mem::take(&mut para.spans);
        if spans.iter().any(|s| !s.text.trim().is_empty()) {
            let block = self.block_for(spans);
            self.push(block);
        }
        if self.blocks.last().is_some_and(|b| *b != Block::PageBreak) {
            self.push(Block::PageBreak);
        }
    }

    /// The block for the current paragraph's properties and `spans`.
    fn block_for(&self, spans: Vec<Span>) -> Block {
        let Some(para) = self.para.as_ref() else {
            return Block::Paragraph(spans);
        };
        let (style_heading, style_list) = para
            .style
            .as_deref()
            .map_or((None, false), |id| style_info(self.styles, id));
        if let Some(level) = para.outline.or(style_heading) {
            return Block::Heading { level, spans };
        }
        let depth = para.list.or_else(|| style_list.then_some(0));
        match depth {
            Some(depth) if !para.no_list => Block::ListItem { depth, spans },
            _ => Block::Paragraph(spans),
        }
    }

    fn finish_para(&mut self) {
        let Some(mut para) = self.para.take() else {
            return;
        };
        let spans = std::mem::take(&mut para.spans);
        if let Some(table) = self.tables.last_mut() {
            let cell = table.cell.get_or_insert_default();
            let text: String = spans.iter().map(|s| s.text.as_str()).collect();
            if !cell.is_empty() {
                cell.push('\n');
            }
            push_capped(cell, text.trim_end(), MAX_CELL);
            return;
        }
        if para.break_before && self.blocks.last().is_some_and(|b| *b != Block::PageBreak) {
            self.push(Block::PageBreak);
        }
        let blank = spans.iter().all(|s| s.text.trim().is_empty());
        let image_ids = std::mem::take(&mut para.image_ids);
        let image = para.image || !image_ids.is_empty();
        self.para = Some(para);
        if !blank {
            let block = self.block_for(spans);
            self.push(block);
        } else if !image
            && self
                .blocks
                .last()
                .is_some_and(|b| !matches!(b, Block::Paragraph(s) if s.is_empty()))
        {
            // Blank lines keep their spacing, but only one in a row and none at the start.
            self.push(Block::Paragraph(Vec::new()));
        }
        if image {
            if image_ids.is_empty() {
                self.push(Block::Image);
            } else {
                for id in image_ids {
                    if let Some(pic) = self.images.get(&id) {
                        self.push(Block::Picture(pic.clone()));
                    } else {
                        self.push(Block::Image);
                    }
                }
            }
        }
        self.para = None;
    }
}

/// Reads the body of a `.docx` (or `.docm`, `.dotx`).
pub fn read_document(reader: impl Read + Seek) -> Result<Document, OfficeError> {
    let mut pkg = Package::open(reader)?;
    let main = pkg.main_part("word/document.xml")?;
    let rels = pkg.rels(&main)?;
    let styles_part = rel_of(&rels, "/styles").unwrap_or_else(|| "word/styles.xml".to_owned());
    // Broken styles only lose heading levels; the text still shows.
    let styles = pkg
        .read(&styles_part, MAX_STYLES)?
        .and_then(|part| parse_styles(&part).ok())
        .unwrap_or_default();
    let mut loader = ImageLoader::new();
    let images = image_map(&mut pkg, &rels, &mut loader);
    let part = pkg.read(&main, MAX_PART)?.ok_or(OfficeError::Malformed)?;
    let mut doc = parse_document(&part, &styles, &images)?;
    doc.truncated |= part.truncated;
    Ok(doc)
}

fn parse_document(
    part: &Part,
    styles: &HashMap<String, ParaStyle>,
    images: &HashMap<String, Picture>,
) -> Result<Document, OfficeError> {
    let mut p = DocParser {
        styles,
        images,
        blocks: Vec::new(),
        text_len: 0,
        full: false,
        para: None,
        tables: Vec::new(),
        in_ppr: false,
        in_rpr: false,
        in_numpr: false,
        in_t: false,
        bold: false,
        italic: false,
        skip: 0,
    };
    let mut xml = Xml::new(part);
    while let Some(event) = xml.next()? {
        if p.full {
            break;
        }
        if p.skip > 0 {
            // Drawings are skipped for text, but their image relationship is kept.
            if let Event::Start(e) | Event::Empty(e) = &event {
                let name = e.local_name();
                if name.as_ref() == "blip" {
                    if let Some(id) = attr(e, "embed") {
                        p.note_image(id);
                    }
                } else if name.as_ref() == "imagedata"
                    && let Some(id) = rel_attr(e).or_else(|| attr(e, "relid"))
                {
                    p.note_image(id);
                }
            }
            match event {
                Event::Start(_) => p.skip += 1,
                Event::End(_) => p.skip -= 1,
                _ => {}
            }
            continue;
        }
        match &event {
            Event::Start(e) => p.start(e, false),
            Event::Empty(e) => {
                p.start(e, true);
                p.end(e.local_name().as_ref());
            }
            Event::End(e) => p.end(e.local_name().as_ref()),
            _ if p.in_t => {
                if let Some(text) = event_text(&event) {
                    p.push_text(&text);
                }
            }
            _ => {}
        }
    }
    while matches!(p.blocks.last(), Some(Block::Paragraph(s)) if s.is_empty()) {
        p.blocks.pop();
    }
    Ok(Document {
        blocks: p.blocks,
        truncated: p.full,
    })
}

// ───────────────────────── Workbooks ─────────────────────────

/// Horizontal alignment of a cell's text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HAlign {
    /// Left for text, right for numbers (Excel's General)
    #[default]
    General,
    /// Left
    Left,
    /// Centered
    Center,
    /// Right
    Right,
}

/// One side of a cell border.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Border {
    /// Border colour (`0xRRGGBB`), or `None` for the theme's text colour
    pub color: Option<u32>,
    /// Line width in pixels at 100% (1 thin, 2 medium, 3 thick)
    pub width: u8,
}

/// The four borders of a cell.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Borders {
    /// Top border
    pub top: Option<Border>,
    /// Right border
    pub right: Option<Border>,
    /// Bottom border
    pub bottom: Option<Border>,
    /// Left border
    pub left: Option<Border>,
}

/// The text and fill look of a cell.
#[derive(Clone, Debug, PartialEq)]
pub struct CellStyle {
    /// Bold
    pub bold: bool,
    /// Italic
    pub italic: bool,
    /// Underlined
    pub underline: bool,
    /// Font colour (`0xRRGGBB`), or `None` for the default
    pub color: Option<u32>,
    /// Font size in points
    pub font_size: f32,
    /// Solid fill colour (`0xRRGGBB`)
    pub fill: Option<u32>,
    /// Cell borders
    pub borders: Borders,
    /// Horizontal alignment
    pub align: HAlign,
}

impl Default for CellStyle {
    fn default() -> Self {
        Self {
            bold: false,
            italic: false,
            underline: false,
            color: None,
            font_size: 11.0,
            fill: None,
            borders: Borders::default(),
            align: HAlign::General,
        }
    }
}

/// One cell's display text, value kind and look.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Cell {
    /// The text, formatted for display (one line)
    pub text: String,
    /// A number (shown right-aligned)
    pub numeric: bool,
    /// Font, fill, borders and alignment
    pub style: CellStyle,
}

/// Height and visibility of one row.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RowInfo {
    /// Height in points (15 by default)
    pub height: f32,
    /// Hidden rows aren't shown
    pub hidden: bool,
}

impl Default for RowInfo {
    fn default() -> Self {
        Self {
            height: 15.0,
            hidden: false,
        }
    }
}

/// Width and visibility of one column.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ColInfo {
    /// Width in Excel character units, when stored in the file
    pub width: Option<f32>,
    /// Hidden columns aren't shown
    pub hidden: bool,
}

/// A merged cell range (0-based, inclusive top-left, with spans).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Merge {
    /// Top row (0-based)
    pub row: u32,
    /// Left column (0-based)
    pub col: u32,
    /// Rows covered (at least 1)
    pub rows: u32,
    /// Columns covered (at least 1)
    pub cols: u32,
}

/// Where a sheet picture sits, in OOXML anchor units (1/9525 px).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Anchor {
    /// Anchored between two cells (top-left and bottom-right)
    TwoCell {
        /// Top row (0-based)
        from_row: u32,
        /// Left column (0-based)
        from_col: u32,
        /// Vertical offset from the top of the row, in EMU
        from_row_off: i64,
        /// Horizontal offset from the left of the column, in EMU
        from_col_off: i64,
        /// Bottom row (0-based)
        to_row: u32,
        /// Right column (0-based)
        to_col: u32,
        /// Vertical offset from the top of the row, in EMU
        to_row_off: i64,
        /// Horizontal offset from the left of the column, in EMU
        to_col_off: i64,
    },
    /// Anchored to one cell with a fixed size
    OneCell {
        /// Row (0-based)
        row: u32,
        /// Column (0-based)
        col: u32,
        /// Vertical offset from the top of the row, in EMU
        row_off: i64,
        /// Horizontal offset from the left of the column, in EMU
        col_off: i64,
        /// Width in EMU
        width: i64,
        /// Height in EMU
        height: i64,
    },
    /// Fixed position and size relative to the top-left of the sheet
    Absolute {
        /// X offset in EMU
        x: i64,
        /// Y offset in EMU
        y: i64,
        /// Width in EMU
        width: i64,
        /// Height in EMU
        height: i64,
    },
}

/// A picture placed on a sheet.
#[derive(Clone, Debug, PartialEq)]
pub struct SheetImage {
    /// Where and how large it is
    pub anchor: Anchor,
    /// The picture bytes and format
    pub picture: Picture,
}

/// The top-left part of a sheet.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sheet {
    /// Rows from row 1, each with cells from column A, up to the last used row and column
    /// (at most [`SHEET_ROWS`] × [`SHEET_COLS`])
    pub rows: Vec<Vec<Cell>>,
    /// Row heights and visibility, parallel to `rows`
    pub row_info: Vec<RowInfo>,
    /// Column widths and visibility, indexed from column A
    pub col_info: Vec<ColInfo>,
    /// Merged ranges
    pub merges: Vec<Merge>,
    /// Pictures layered over the grid
    pub images: Vec<SheetImage>,
    /// The sheet has rows past [`SHEET_ROWS`]
    pub more_rows: bool,
    /// The sheet has columns past [`SHEET_COLS`]
    pub more_cols: bool,
    /// Rows in the sheet per its stored dimension, when known
    pub total_rows: Option<u32>,
    /// A part was larger than the preview reads (cells may be missing)
    pub truncated: bool,
}

impl Sheet {
    /// Columns shown (the widest row).
    pub fn columns(&self) -> usize {
        self.rows.iter().map(Vec::len).max().unwrap_or(0)
    }

    /// Row height and visibility for row `r` (0-based).
    pub fn row(&self, r: usize) -> RowInfo {
        self.row_info.get(r).copied().unwrap_or_default()
    }

    /// Column width and visibility for column `c` (0-based).
    pub fn column(&self, c: usize) -> ColInfo {
        self.col_info.get(c).copied().unwrap_or_default()
    }
}

/// A workbook's sheet names and one sheet's cells.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Workbook {
    /// Names of the visible sheets, in tab order
    pub names: Vec<String>,
    /// Which of them `sheet` is
    pub index: usize,
    /// The cells of sheet `index`
    pub sheet: Sheet,
}

/// Column letters for a 0-based column index (0 → A, 26 → AA).
pub fn column_name(index: u32) -> String {
    let mut n = index + 1;
    let mut out = Vec::new();
    while n > 0 {
        let rem = (n - 1) % 26;
        out.push(char::from(b'A' + u8::try_from(rem).unwrap_or(0)));
        n = (n - 1) / 26;
    }
    out.iter().rev().collect()
}

/// A cell reference ("B12") as 1-based (column, row); either may be missing ("B", "12").
fn parse_ref(r: &str) -> (Option<u32>, Option<u32>) {
    let r = r.trim_start_matches('$');
    let split = r
        .find(|c: char| !c.is_ascii_alphabetic())
        .unwrap_or(r.len());
    let (letters, digits) = r.split_at(split);
    let col = if letters.is_empty() || letters.len() > 3 {
        None
    } else {
        letters.bytes().try_fold(0_u32, |acc, b| {
            Some(acc * 26 + u32::from(b.to_ascii_uppercase().checked_sub(b'A')?) + 1)
        })
    };
    (col, digits.trim_start_matches('$').parse().ok())
}

/// How a cell's number is shown.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Format {
    /// As stored
    General,
    /// Times 100 with a percent sign and this many decimals
    Percent(usize),
    /// A decimal number with optional thousands separators, currency and literals
    Number(NumberFormat),
    /// A date and/or time of day
    Date {
        date: bool,
        time: bool,
        seconds: bool,
    },
}

/// A number format's layout (`#,##0.00`, `$#,##0`, ...).
#[derive(Clone, Debug, PartialEq, Eq)]
struct NumberFormat {
    decimals: usize,
    thousands: bool,
    prefix: String,
    suffix: String,
    parentheses_negative: bool,
}

/// Built-in number format ids (ECMA-376 §18.8.30, plus the East Asian date ids).
fn builtin_format(id: u32) -> Format {
    const DATE: Format = Format::Date {
        date: true,
        time: false,
        seconds: false,
    };
    let number = |decimals, thousands, prefix: &str, parentheses_negative| {
        Format::Number(NumberFormat {
            decimals,
            thousands,
            prefix: prefix.to_owned(),
            suffix: String::new(),
            parentheses_negative,
        })
    };
    match id {
        1 => number(0, false, "", false),
        2 => number(2, false, "", false),
        3 => number(0, true, "", false),
        4 => number(2, true, "", false),
        5..=8 => number(2, true, "$", false),
        9 => Format::Percent(0),
        10 => Format::Percent(2),
        14..=17 | 27..=31 | 36 | 50..=58 => DATE,
        22 => Format::Date {
            date: true,
            time: true,
            seconds: false,
        },
        18 | 20 | 32 | 33 => Format::Date {
            date: false,
            time: true,
            seconds: false,
        },
        19 | 21 | 34 | 35 | 45..=47 => Format::Date {
            date: false,
            time: true,
            seconds: true,
        },
        37 | 38 => number(0, true, "", true),
        39 | 40 => number(2, true, "", true),
        41..=44 => number(2, true, "$", true),
        _ => Format::General,
    }
}

/// Splits a format code into `;`-separated sections, ignoring quoted/bracketed separators.
fn format_sections(code: &str) -> Vec<&str> {
    let mut sections = Vec::new();
    let mut start = 0;
    let mut chars = code.char_indices().peekable();
    let (mut quote, mut bracket) = (false, false);
    while let Some((i, c)) = chars.next() {
        if quote {
            quote = c != '"';
        } else if bracket {
            bracket = c != ']';
        } else {
            match c {
                '"' => quote = true,
                '[' => bracket = true,
                '\\' => {
                    chars.next();
                }
                ';' => {
                    sections.push(&code[start..i]);
                    start = i + 1;
                }
                _ => {}
            }
        }
    }
    sections.push(&code[start..]);
    sections
}

/// A literal or pattern character of a number format section.
enum FmtTok {
    Lit(String),
    Pat(char),
}

/// Tokenizes one section: quoted/escaped text and currency symbols are literals, everything else
/// is a lowercase pattern character.
fn format_tokens(section: &str) -> Vec<FmtTok> {
    let mut toks = Vec::new();
    let mut chars = section.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                let mut lit = String::new();
                for q in chars.by_ref() {
                    if q == '"' {
                        break;
                    }
                    lit.push(q);
                }
                if !lit.is_empty() {
                    toks.push(FmtTok::Lit(lit));
                }
            }
            '\\' => {
                if let Some(next) = chars.next() {
                    toks.push(FmtTok::Lit(next.to_string()));
                }
            }
            '_' | '*' => {
                chars.next();
            }
            '[' => {
                let inner: String = chars.by_ref().take_while(|&b| b != ']').collect();
                let lower = inner.to_ascii_lowercase();
                if !inner.is_empty() && lower.chars().all(|c| matches!(c, 'h' | 'm' | 's')) {
                    for ch in lower.chars() {
                        toks.push(FmtTok::Pat(ch));
                    }
                } else if let Some(rest) = inner.strip_prefix('$') {
                    // [$¥-804]: the currency symbol before the locale id.
                    let sym = rest.split('-').next().unwrap_or("");
                    if !sym.is_empty() {
                        toks.push(FmtTok::Lit(sym.to_owned()));
                    }
                }
            }
            c => toks.push(FmtTok::Pat(c.to_ascii_lowercase())),
        }
    }
    toks
}

/// Whether a `;`-separated negative section wraps its number in parentheses.
fn negative_in_parens(section: &str) -> bool {
    let mut s = section.trim();
    while let Some(rest) = s.strip_prefix('[') {
        let Some(end) = rest.find(']') else { break };
        s = rest[end + 1..].trim_start();
    }
    let Some(inner) = s.strip_prefix('(') else {
        return false;
    };
    inner.trim_end().ends_with(')')
}

/// Whether a token is a numeric digit placeholder (`0`, `#`, `?`).
const fn is_placeholder(c: char) -> bool {
    matches!(c, '0' | '#' | '?')
}

/// Classifies a custom format code ("yyyy-mm-dd", "0.0%", "#,##0.00", "$#,##0.00").
fn classify_format(code: &str) -> Format {
    let sections = format_sections(code);
    let toks = format_tokens(sections[0]);
    let mut pattern = String::new();
    for tok in &toks {
        if let FmtTok::Pat(c) = tok {
            pattern.push(*c);
        }
    }
    if pattern.contains("general") || pattern.trim() == "@" {
        return Format::General;
    }
    let has = |c: char| pattern.contains(c);
    let placeholders: Vec<usize> = toks
        .iter()
        .enumerate()
        .filter_map(|(i, tok)| match tok {
            FmtTok::Pat(c) if is_placeholder(*c) => Some(i),
            _ => None,
        })
        .collect();
    let digits = !placeholders.is_empty();
    let date = has('y') || has('d') || (has('m') && !has('h') && !has('s') && !digits);
    let time = has('h') || has('s');
    if date || time {
        return Format::Date {
            date,
            time,
            seconds: has('s'),
        };
    }
    if let Some(pct) = toks.iter().position(|t| matches!(t, FmtTok::Pat('%'))) {
        let decimals = toks[..pct]
            .iter()
            .rposition(|t| matches!(t, FmtTok::Pat('.')))
            .map_or(0, |dot| {
                toks[dot + 1..pct]
                    .iter()
                    .filter(|t| matches!(t, FmtTok::Pat(c) if is_placeholder(*c)))
                    .count()
            });
        return Format::Percent(decimals.min(10));
    }
    // Scientific notation and text placeholders stay as stored.
    let scientific = pattern
        .find('e')
        .is_some_and(|i| pattern[i + 1..].starts_with(['+', '-']));
    if !digits || scientific || pattern.contains('@') {
        return Format::General;
    }
    let (Some(&first), Some(&last)) = (placeholders.first(), placeholders.last()) else {
        return Format::General;
    };
    let mut decimals = 0_usize;
    let mut thousands = false;
    let mut after_dot = false;
    for tok in &toks[first..=last] {
        match tok {
            FmtTok::Pat('.') => after_dot = true,
            FmtTok::Pat(',') if !after_dot => thousands = true,
            FmtTok::Pat(c) if is_placeholder(*c) => {
                if after_dot {
                    decimals += 1;
                }
            }
            _ => {}
        }
    }
    let literal = |slice: &[FmtTok]| -> String {
        let mut out = String::new();
        for tok in slice {
            match tok {
                FmtTok::Lit(s) => out.push_str(s),
                FmtTok::Pat(c) => out.push(*c),
            }
            if out.chars().count() >= 64 {
                break;
            }
        }
        out.chars().take(64).collect()
    };
    let prefix = literal(&toks[..first]);
    let suffix = literal(&toks[last + 1..]);
    Format::Number(NumberFormat {
        decimals: decimals.min(10),
        thousands,
        prefix,
        suffix,
        parentheses_negative: sections.get(1).is_some_and(|s| negative_in_parens(s)),
    })
}

/// Default Office theme colours, indexed as SpreadsheetML's `theme` attribute.
const DEFAULT_THEME: [u32; 12] = [
    0xFFFFFF, 0x000000, 0xE7E6E6, 0x44546A, 0x4472C4, 0xED7D31, 0xA5A5A5, 0xFFC000, 0x5B9BD5,
    0x70AD47, 0x0563C1, 0x954F72,
];

/// Default legacy indexed colour palette (ECMA-376 §18.8.27).
const DEFAULT_INDEXED: [u32; 64] = [
    0x000000, 0xFFFFFF, 0xFF0000, 0x00FF00, 0x0000FF, 0xFFFF00, 0xFF00FF, 0x00FFFF, 0x000000,
    0xFFFFFF, 0xFF0000, 0x00FF00, 0x0000FF, 0xFFFF00, 0xFF00FF, 0x00FFFF, 0x800000, 0x008000,
    0x000080, 0x808000, 0x800080, 0x008080, 0xC0C0C0, 0x808080, 0x9999FF, 0x993366, 0xFFFFCC,
    0xCCFFFF, 0x660066, 0xFF8080, 0x0066CC, 0xCCCCFF, 0x000080, 0xFF00FF, 0xFFFF00, 0x00FFFF,
    0x800080, 0x800000, 0x008080, 0x0000FF, 0x00CCFF, 0xCCFFFF, 0xCCFFCC, 0xFFFF99, 0x99CCFF,
    0xFF99CC, 0xCC99FF, 0xFFCC99, 0x3366FF, 0x33CCCC, 0x99CC00, 0xFFCC00, 0xFF9900, 0xFF6600,
    0x666699, 0x969696, 0x003366, 0x339966, 0x003300, 0x333300, 0x993300, 0x993366, 0x333399,
    0x333333,
];

#[derive(Clone, Copy, Debug)]
enum RawColor {
    Rgb(u32),
    Theme(u32, f32),
    Indexed(u32),
}

impl RawColor {
    fn from_attrs(e: &BytesStart) -> Option<Self> {
        if let Some(rgb) = attr(e, "rgb") {
            return parse_rgb_hex(&rgb).map(Self::Rgb);
        }
        if let Some(theme) = attr(e, "theme").and_then(|v| v.parse::<u32>().ok()) {
            let tint = attr(e, "tint")
                .and_then(|v| v.parse::<f32>().ok())
                .unwrap_or(0.0)
                .clamp(-1.0, 1.0);
            return Some(Self::Theme(theme, tint));
        }
        if let Some(indexed) = attr(e, "indexed").and_then(|v| v.parse::<u32>().ok()) {
            return Some(Self::Indexed(indexed));
        }
        None
    }
}

fn parse_rgb_hex(value: &str) -> Option<u32> {
    let s = value.trim().trim_start_matches('#');
    if !matches!(s.len(), 6 | 8) {
        return None;
    }
    u32::from_str_radix(s, 16).ok().map(|v| v & 0x00FF_FFFF)
}

/// Applies an OOXML theme tint (positive lightens toward white, negative darkens).
fn apply_tint(rgb: u32, tint: f32) -> u32 {
    if tint == 0.0 {
        return rgb;
    }
    let r = f32::from(u8::try_from((rgb >> 16) & 0xFF).unwrap_or(0)) / 255.0;
    let g = f32::from(u8::try_from((rgb >> 8) & 0xFF).unwrap_or(0)) / 255.0;
    let b = f32::from(u8::try_from(rgb & 0xFF).unwrap_or(0)) / 255.0;
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) / 2.0;
    let (h, s) = if (max - min).abs() < 1e-6 {
        (0.0, 0.0)
    } else {
        let d = max - min;
        let s = if l > 0.5 {
            d / (2.0 - max - min)
        } else {
            d / (max + min)
        };
        let h = if (max - r).abs() < 1e-6 {
            ((g - b) / d + if g < b { 6.0 } else { 0.0 }) / 6.0
        } else if (max - g).abs() < 1e-6 {
            ((b - r) / d + 2.0) / 6.0
        } else {
            ((r - g) / d + 4.0) / 6.0
        };
        (h, s)
    };
    let l = if tint < 0.0 {
        l * (1.0 + tint)
    } else {
        l * (1.0 - tint) + tint
    }
    .clamp(0.0, 1.0);
    let hue = |p: f32, q: f32, t: f32| -> f32 {
        let mut t = t;
        if t < 0.0 {
            t += 1.0;
        }
        if t > 1.0 {
            t -= 1.0;
        }
        if t < 1.0 / 6.0 {
            p + (q - p) * 6.0 * t
        } else if t < 0.5 {
            q
        } else if t < 2.0 / 3.0 {
            p + (q - p) * (2.0 / 3.0 - t) * 6.0
        } else {
            p
        }
    };
    let (r, g, b) = if s == 0.0 {
        (l, l, l)
    } else {
        let q = if l < 0.5 {
            l * (1.0 + s)
        } else {
            l + s - l * s
        };
        let p = 2.0 * l - q;
        (
            hue(p, q, h + 1.0 / 3.0),
            hue(p, q, h),
            hue(p, q, h - 1.0 / 3.0),
        )
    };
    let c = |v: f32| u32::from((v.clamp(0.0, 1.0) * 255.0).round() as u8);
    (c(r) << 16) | (c(g) << 8) | c(b)
}

fn resolve_color(raw: Option<RawColor>, theme: &[u32; 12], indexed: &[u32]) -> Option<u32> {
    match raw? {
        RawColor::Rgb(rgb) => Some(rgb),
        RawColor::Theme(index, tint) => theme
            .get(usize::try_from(index).ok()?)
            .map(|&rgb| apply_tint(rgb, tint)),
        RawColor::Indexed(index) => {
            let index = usize::try_from(index).ok()?;
            if index < 64 {
                indexed
                    .get(index)
                    .or_else(|| DEFAULT_INDEXED.get(index))
                    .copied()
            } else {
                None
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct RawBorderSide {
    width: u8,
    color: Option<RawColor>,
}

#[derive(Clone, Debug, Default)]
struct RawBorder {
    top: Option<RawBorderSide>,
    right: Option<RawBorderSide>,
    bottom: Option<RawBorderSide>,
    left: Option<RawBorderSide>,
}

#[derive(Clone, Debug, Default)]
struct RawFont {
    bold: bool,
    italic: bool,
    underline: bool,
    size: Option<f32>,
    color: Option<RawColor>,
}

#[derive(Clone, Debug, Default)]
struct RawFill {
    color: Option<RawColor>,
}

#[derive(Clone, Debug, Default)]
struct RawXf {
    num_fmt: Option<u32>,
    font: Option<u32>,
    fill: Option<u32>,
    border: Option<u32>,
    xf_id: Option<u32>,
    align: Option<HAlign>,
}

/// Number format and look for one `cellXfs` entry.
#[derive(Clone, Debug, PartialEq)]
struct XfStyle {
    format: Format,
    style: CellStyle,
}

#[derive(Clone, Copy)]
enum BorderSide {
    Left,
    Right,
    Top,
    Bottom,
}

fn assign_border(border: &mut RawBorder, side: BorderSide, value: Option<RawBorderSide>) {
    match side {
        BorderSide::Left => border.left = value,
        BorderSide::Right => border.right = value,
        BorderSide::Top => border.top = value,
        BorderSide::Bottom => border.bottom = value,
    }
}

fn parse_attr_u32(e: &BytesStart, name: &str) -> Option<u32> {
    attr(e, name).and_then(|v| v.parse().ok())
}

fn border_width(style: &str) -> u8 {
    match style.to_ascii_lowercase().as_str() {
        "medium" | "mediumdashed" | "mediumdashdot" | "mediumdashdotdot" | "double" => 2,
        "thick" => 3,
        "none" => 0,
        _ => 1,
    }
}

fn horizontal_align(value: &str) -> HAlign {
    match value.to_ascii_lowercase().as_str() {
        "left" | "justify" | "distributed" => HAlign::Left,
        "center" | "centercontinuous" => HAlign::Center,
        "right" => HAlign::Right,
        _ => HAlign::General,
    }
}

fn resolve_borders(raw: Option<&RawBorder>, theme: &[u32; 12], indexed: &[u32]) -> Borders {
    let side = |s: Option<RawBorderSide>| {
        s.map(|s| Border {
            color: resolve_color(s.color, theme, indexed),
            width: s.width,
        })
    };
    let Some(raw) = raw else {
        return Borders::default();
    };
    Borders {
        top: side(raw.top),
        right: side(raw.right),
        bottom: side(raw.bottom),
        left: side(raw.left),
    }
}

/// Parses `styles.xml`: fonts, fills, borders, alignment and number formats per cell style.
#[allow(clippy::too_many_lines, reason = "one pass over the style sheet XML")]
fn parse_styles_xml(part: &Part, theme: &[u32; 12]) -> Result<Vec<XfStyle>, OfficeError> {
    let mut custom: HashMap<u32, String> = HashMap::new();
    let mut fonts: Vec<RawFont> = Vec::new();
    let mut fills: Vec<RawFill> = Vec::new();
    let mut borders: Vec<RawBorder> = Vec::new();
    let mut style_xfs: Vec<RawXf> = Vec::new();
    let mut cell_xfs: Vec<RawXf> = Vec::new();
    let mut indexed_colors: Vec<u32> = Vec::new();
    let (mut in_fonts, mut in_fills, mut in_borders) = (false, false, false);
    let (mut in_style_xfs, mut in_cell_xfs, mut in_indexed) = (false, false, false);
    let mut font: Option<RawFont> = None;
    let mut fill: Option<RawFill> = None;
    let mut pattern_type: Option<String> = None;
    let mut fill_fg: Option<RawColor> = None;
    let mut border: Option<RawBorder> = None;
    let mut border_side: Option<(BorderSide, RawBorderSide)> = None;
    let mut xf: Option<RawXf> = None;
    let mut xml = Xml::new(part);
    let push_xf =
        |cell_xfs: &mut Vec<RawXf>, style_xfs: &mut Vec<RawXf>, in_cell: bool, x: RawXf| {
            if in_cell {
                cell_xfs.push(x);
            } else {
                style_xfs.push(x);
            }
        };
    while let Some(event) = xml.next()? {
        match &event {
            Event::Start(e) | Event::Empty(e) => {
                let empty = matches!(event, Event::Empty(_));
                let name = e.local_name();
                let name = name.as_ref();
                match name {
                    "numFmt" => {
                        if let (Some(id), Some(code)) =
                            (parse_attr_u32(e, "numFmtId"), attr(e, "formatCode"))
                        {
                            custom.insert(id, code);
                        }
                    }
                    "fonts" => in_fonts = !empty,
                    "font" if in_fonts => {
                        if empty {
                            fonts.push(RawFont::default());
                        } else {
                            font = Some(RawFont::default());
                        }
                    }
                    "b" if font.is_some() => {
                        if let Some(f) = font.as_mut() {
                            f.bold = attr(e, "val")
                                .is_none_or(|v| !matches!(v.as_str(), "0" | "false" | "off"));
                        }
                    }
                    "i" if font.is_some() => {
                        if let Some(f) = font.as_mut() {
                            f.italic = attr(e, "val")
                                .is_none_or(|v| !matches!(v.as_str(), "0" | "false" | "off"));
                        }
                    }
                    "u" if font.is_some() => {
                        if let Some(f) = font.as_mut() {
                            f.underline = attr(e, "val")
                                .is_none_or(|v| !matches!(v.as_str(), "none" | "0" | "false"));
                        }
                    }
                    "sz" if font.is_some() => {
                        if let Some(size) = attr(e, "val")
                            .and_then(|v| v.parse::<f32>().ok())
                            .filter(|v| v.is_finite() && *v > 0.0)
                            && let Some(f) = font.as_mut()
                        {
                            f.size = Some(size.clamp(1.0, 409.0));
                        }
                    }
                    "color" if font.is_some() => {
                        if let Some(f) = font.as_mut() {
                            f.color = RawColor::from_attrs(e);
                        }
                    }
                    "fills" => in_fills = !empty,
                    "fill" if in_fills => {
                        if empty {
                            fills.push(RawFill::default());
                        } else {
                            fill = Some(RawFill::default());
                            pattern_type = None;
                            fill_fg = None;
                        }
                    }
                    "patternFill" if fill.is_some() => {
                        pattern_type = attr(e, "patternType");
                        if empty {
                            if let Some(f) = fill.as_mut()
                                && pattern_type.as_deref() == Some("solid")
                            {
                                f.color = fill_fg.take();
                            }
                            pattern_type = None;
                        }
                    }
                    "fgColor" if fill.is_some() => fill_fg = RawColor::from_attrs(e),
                    "borders" => in_borders = !empty,
                    "border" if in_borders => {
                        if empty {
                            borders.push(RawBorder::default());
                        } else {
                            border = Some(RawBorder::default());
                        }
                    }
                    "left" | "right" | "top" | "bottom" if border.is_some() => {
                        let side = match name {
                            "left" => BorderSide::Left,
                            "right" => BorderSide::Right,
                            "top" => BorderSide::Top,
                            _ => BorderSide::Bottom,
                        };
                        let width = attr(e, "style").as_deref().map_or(0, border_width);
                        if width > 0 {
                            let raw = RawBorderSide { width, color: None };
                            if empty {
                                if let Some(b) = border.as_mut() {
                                    assign_border(b, side, Some(raw));
                                }
                            } else {
                                border_side = Some((side, raw));
                            }
                        }
                    }
                    "color" if border_side.is_some() => {
                        if let Some((_, side)) = border_side.as_mut() {
                            side.color = RawColor::from_attrs(e);
                        }
                    }
                    "cellStyleXfs" => in_style_xfs = !empty,
                    "cellXfs" => in_cell_xfs = !empty,
                    "xf" if in_style_xfs || in_cell_xfs => {
                        let new_xf = RawXf {
                            num_fmt: parse_attr_u32(e, "numFmtId"),
                            font: parse_attr_u32(e, "fontId"),
                            fill: parse_attr_u32(e, "fillId"),
                            border: parse_attr_u32(e, "borderId"),
                            xf_id: parse_attr_u32(e, "xfId"),
                            align: None,
                        };
                        if empty {
                            push_xf(&mut cell_xfs, &mut style_xfs, in_cell_xfs, new_xf);
                        } else {
                            xf = Some(new_xf);
                        }
                    }
                    "alignment" if xf.is_some() => {
                        if let Some(h) = attr(e, "horizontal")
                            && let Some(x) = xf.as_mut()
                        {
                            x.align = Some(horizontal_align(&h));
                        }
                    }
                    "indexedColors" => in_indexed = !empty,
                    "rgbColor" if in_indexed => {
                        if let Some(rgb) = attr(e, "rgb").and_then(|s| parse_rgb_hex(&s)) {
                            indexed_colors.push(rgb);
                        }
                    }
                    _ => {}
                }
            }
            Event::End(e) => {
                let name = e.local_name();
                match name.as_ref() {
                    "fonts" => in_fonts = false,
                    "font" => {
                        if let Some(f) = font.take() {
                            fonts.push(f);
                        }
                    }
                    "patternFill" => {
                        if let Some(f) = fill.as_mut()
                            && pattern_type.as_deref() == Some("solid")
                        {
                            f.color = fill_fg.take();
                        }
                        pattern_type = None;
                        fill_fg = None;
                    }
                    "fill" => {
                        if let Some(f) = fill.take() {
                            fills.push(f);
                        }
                    }
                    "left" | "right" | "top" | "bottom" => {
                        if let Some((side, raw)) = border_side.take()
                            && let Some(b) = border.as_mut()
                        {
                            assign_border(b, side, Some(raw));
                        }
                    }
                    "borders" => in_borders = false,
                    "border" => {
                        if let Some(b) = border.take() {
                            borders.push(b);
                        }
                    }
                    "cellStyleXfs" => in_style_xfs = false,
                    "cellXfs" => in_cell_xfs = false,
                    "xf" => {
                        if let Some(x) = xf.take() {
                            push_xf(&mut cell_xfs, &mut style_xfs, in_cell_xfs, x);
                        }
                    }
                    "indexedColors" => in_indexed = false,
                    _ => {}
                }
            }
            _ => {}
        }
    }
    let indexed: Vec<u32> = if indexed_colors.is_empty() {
        DEFAULT_INDEXED.to_vec()
    } else {
        indexed_colors
    };
    let mut out = Vec::with_capacity(cell_xfs.len());
    for xf in &cell_xfs {
        let base = xf.xf_id.and_then(|id| style_xfs.get(id as usize));
        let font_id = usize::try_from(xf.font.or(base.and_then(|b| b.font)).unwrap_or(0))
            .unwrap_or(usize::MAX);
        let fill_id = usize::try_from(xf.fill.or(base.and_then(|b| b.fill)).unwrap_or(0))
            .unwrap_or(usize::MAX);
        let border_id = usize::try_from(xf.border.or(base.and_then(|b| b.border)).unwrap_or(0))
            .unwrap_or(usize::MAX);
        let num_fmt_id = xf.num_fmt.or(base.and_then(|b| b.num_fmt)).unwrap_or(0);
        let align = xf
            .align
            .or_else(|| base.and_then(|b| b.align))
            .unwrap_or(HAlign::General);
        let font = fonts.get(font_id).cloned().unwrap_or_default();
        let style = CellStyle {
            bold: font.bold,
            italic: font.italic,
            underline: font.underline,
            color: resolve_color(font.color, theme, &indexed),
            font_size: font.size.unwrap_or(11.0),
            fill: fills
                .get(fill_id)
                .and_then(|f| resolve_color(f.color, theme, &indexed)),
            borders: resolve_borders(borders.get(border_id), theme, &indexed),
            align,
        };
        let format = custom
            .get(&num_fmt_id)
            .map_or_else(|| builtin_format(num_fmt_id), |c| classify_format(c));
        out.push(XfStyle { format, style });
    }
    Ok(out)
}

fn theme_slot(name: &str) -> Option<usize> {
    match name.to_ascii_lowercase().as_str() {
        "lt1" => Some(0),
        "dk1" => Some(1),
        "lt2" => Some(2),
        "dk2" => Some(3),
        "accent1" => Some(4),
        "accent2" => Some(5),
        "accent3" => Some(6),
        "accent4" => Some(7),
        "accent5" => Some(8),
        "accent6" => Some(9),
        "hlink" => Some(10),
        "folhlink" => Some(11),
        _ => None,
    }
}

/// Reads the theme's colour scheme (`xl/theme/theme1.xml`); broken parts fall back to the
/// default Office palette.
fn parse_theme(part: &Part) -> [u32; 12] {
    let mut palette = DEFAULT_THEME;
    let mut slot: Option<String> = None;
    let mut xml = Xml::new(part);
    loop {
        let event = match xml.next() {
            Ok(Some(event)) => event,
            _ => break,
        };
        match &event {
            Event::Start(e) | Event::Empty(e) => {
                let name = e.local_name();
                let name = name.as_ref();
                if let Some(index) = theme_slot(name) {
                    slot = Some(name.to_ascii_lowercase());
                    let _ = index;
                } else if name == "srgbClr" {
                    if let Some(index) = slot.as_deref().and_then(theme_slot)
                        && let Some(rgb) = attr(&e, "val").and_then(|s| parse_rgb_hex(&s))
                    {
                        palette[index] = rgb;
                    }
                } else if name == "sysClr" {
                    if let Some(index) = slot.as_deref().and_then(theme_slot) {
                        let rgb =
                            attr(&e, "lastClr")
                                .and_then(|s| parse_rgb_hex(&s))
                                .or_else(|| match attr(&e, "val").as_deref() {
                                    Some("windowText") => Some(0x000000),
                                    Some("window") => Some(0xFFFFFF),
                                    _ => None,
                                });
                        if let Some(rgb) = rgb {
                            palette[index] = rgb;
                        }
                    }
                }
            }
            Event::End(e) => {
                if slot.as_deref() == Some(e.local_name().as_ref()) {
                    slot = None;
                }
            }
            _ => {}
        }
    }
    palette
}

/// The calendar date `days` after `base` (an Excel serial's day count). `None` past year 9999.
fn serial_date(base: jiff::civil::Date, days: i64) -> Option<jiff::civil::Date> {
    base.checked_add(jiff::Span::new().try_days(days).ok()?)
        .ok()
}

/// A date serial as "2024-03-15", "13:45" or both. `None` for values no date format shows.
fn format_date(
    value: f64,
    date1904: bool,
    (date, time, seconds): (bool, bool, bool),
) -> Option<String> {
    // Excel shows #### for negative dates and anything past 9999-12-31.
    if !value.is_finite() || !(0.0..2_958_466.0).contains(&value) {
        return None;
    }
    let mut days = value.floor() as i64;
    let mut secs = ((value - value.floor()) * 86_400.0).round() as i64;
    if secs >= 86_400 {
        days += 1;
        secs -= 86_400;
    }
    let mut out = String::new();
    if date {
        let (y, m, d) = if date1904 {
            let date = serial_date(jiff::civil::date(1904, 1, 1), days)?;
            (i32::from(date.year()), date.month(), date.day())
        } else if days == 60 {
            // Lotus' phantom 1900-02-29, kept by Excel
            (1900, 2, 29)
        } else if days == 0 {
            (1900, 1, 0)
        } else {
            // Serials before the phantom day count from 1899-12-31, later ones from 1899-12-30.
            let base = if days < 60 {
                jiff::civil::date(1899, 12, 31)
            } else {
                jiff::civil::date(1899, 12, 30)
            };
            let date = serial_date(base, days)?;
            (i32::from(date.year()), date.month(), date.day())
        };
        let _ = write!(out, "{y:04}-{m:02}-{d:02}");
    }
    if time {
        if !out.is_empty() {
            out.push(' ');
        }
        let _ = write!(out, "{:02}:{:02}", secs / 3600, secs / 60 % 60);
        if seconds {
            let _ = write!(out, ":{:02}", secs % 60);
        }
    }
    Some(out)
}

/// Inserts `,` thousands separators into the integer part of a formatted number.
fn group_thousands(text: &str) -> String {
    let (sign, rest) = text
        .strip_prefix('-')
        .map_or(("", text), |rest| ("-", rest));
    let (int, frac) = rest
        .split_once('.')
        .map_or((rest, None), |(a, b)| (a, Some(b)));
    let mut out = String::with_capacity(text.len() + int.len() / 3);
    out.push_str(sign);
    for (i, ch) in int.chars().enumerate() {
        if i > 0 && (int.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    if let Some(frac) = frac {
        out.push('.');
        out.push_str(frac);
    }
    out
}

/// A stored number shown with its cell's format.
fn format_number(raw: &str, format: &Format, date1904: bool) -> String {
    let Ok(value) = raw.trim().parse::<f64>() else {
        return raw.to_owned();
    };
    match format {
        Format::General => raw.to_owned(),
        Format::Percent(decimals) => format!("{:.decimals$}%", value * 100.0),
        Format::Number(nf) => {
            let mut body = format!("{:.*}", nf.decimals, value.abs());
            if nf.thousands {
                body = group_thousands(&body);
            }
            if value < 0.0 {
                if nf.parentheses_negative {
                    format!("{}({body}){}", nf.prefix, nf.suffix)
                } else {
                    format!("-{}{body}{}", nf.prefix, nf.suffix)
                }
            } else {
                format!("{}{body}{}", nf.prefix, nf.suffix)
            }
        }
        Format::Date {
            date,
            time,
            seconds,
        } => {
            format_date(value, date1904, (*date, *time, *seconds)).unwrap_or_else(|| raw.to_owned())
        }
    }
}

/// A cell as stored.
enum RawValue {
    Number(String),
    Shared(usize),
    Text(String),
    Empty,
}

struct RawCell {
    row: u32,
    col: u32,
    value: RawValue,
    style: usize,
}

/// What one pass over a worksheet part finds besides its cells.
struct ParsedSheet {
    cells: Vec<RawCell>,
    merges: Vec<Merge>,
    row_info: BTreeMap<u32, RowInfo>,
    col_info: BTreeMap<u32, ColInfo>,
    drawing: Option<String>,
    default_row_height: f32,
}

/// A merged range from `"B2:D4"` as a 0-based [`Merge`] within the preview bounds.
fn parse_merge(reference: &str) -> Option<Merge> {
    let (start, end) = reference
        .split_once(':')
        .map_or((reference, reference), |(a, b)| (a, b));
    let (c1, r1) = parse_ref(start);
    let (c2, r2) = parse_ref(end);
    let (Some(c1), Some(r1), Some(c2), Some(r2)) = (c1, r1, c2, r2) else {
        return None;
    };
    if c1 == 0 || r1 == 0 || c2 == 0 || r2 == 0 {
        return None;
    }
    let (top, left, bottom, right) = (r1 - 1, c1 - 1, r2 - 1, c2 - 1);
    if bottom < top || right < left || top >= SHEET_ROWS || left >= SHEET_COLS {
        return None;
    }
    let rows = (bottom - top + 1).min(SHEET_ROWS - top);
    let cols = (right - left + 1).min(SHEET_COLS - left);
    if rows <= 1 && cols <= 1 {
        return None;
    }
    Some(Merge {
        row: top,
        col: left,
        rows,
        cols,
    })
}

/// Cells and layout of a sheet part in the first [`SHEET_ROWS`] × [`SHEET_COLS`].
#[allow(clippy::too_many_lines, reason = "one pass over the sheet XML")]
fn parse_sheet(part: &Part, sheet: &mut Sheet) -> Result<ParsedSheet, OfficeError> {
    struct Pending {
        row: u32,
        col: u32,
        kind: Option<String>,
        style: usize,
        explicit_style: bool,
        value: String,
        inline: String,
    }
    let mut cells = Vec::new();
    let mut merges = Vec::new();
    let mut row_info = BTreeMap::new();
    let mut col_info = BTreeMap::new();
    let mut drawing = None;
    let mut default_row_height = 15.0_f32;
    let mut row = 0_u32;
    let mut col = 0_u32;
    let mut cell: Option<Pending> = None;
    let (mut in_v, mut in_is, mut in_t, mut in_cols) = (false, false, false, false);
    let mut skip = 0_usize;
    let mut xml = Xml::new(part);
    let finish = |cell: Pending, cells: &mut Vec<RawCell>| {
        let styled = cell.explicit_style || cell.style != 0;
        let value = match cell.kind.as_deref() {
            Some("s") => match cell.value.trim().parse() {
                Ok(ix) => RawValue::Shared(ix),
                Err(_) if styled => RawValue::Empty,
                Err(_) => return,
            },
            Some("inlineStr") => {
                if cell.inline.is_empty() {
                    if styled {
                        RawValue::Empty
                    } else {
                        return;
                    }
                } else {
                    RawValue::Text(cell.inline)
                }
            }
            Some("b") => RawValue::Text(
                if cell.value.trim() == "1" {
                    "TRUE"
                } else {
                    "FALSE"
                }
                .to_owned(),
            ),
            Some("str" | "e") => {
                if cell.value.is_empty() {
                    if styled {
                        RawValue::Empty
                    } else {
                        return;
                    }
                } else {
                    RawValue::Text(cell.value)
                }
            }
            Some("d") => {
                let text = cell.value.trim_end_matches("T00:00:00").to_owned();
                if text.is_empty() {
                    if styled {
                        RawValue::Empty
                    } else {
                        return;
                    }
                } else {
                    RawValue::Text(text)
                }
            }
            _ if cell.value.trim().is_empty() => {
                if styled {
                    RawValue::Empty
                } else {
                    return;
                }
            }
            _ => RawValue::Number(cell.value),
        };
        cells.push(RawCell {
            row: cell.row,
            col: cell.col,
            value,
            style: cell.style,
        });
    };
    while let Some(event) = xml.next()? {
        if skip > 0 {
            match event {
                Event::Start(_) => skip += 1,
                Event::End(_) => skip -= 1,
                _ => {}
            }
            continue;
        }
        match &event {
            Event::Start(e) | Event::Empty(e) => {
                let empty = matches!(event, Event::Empty(_));
                match e.local_name().as_ref() {
                    "dimension" => {
                        if let Some(r) = attr(e, "ref") {
                            let last = r.rsplit(':').next().unwrap_or(&r);
                            sheet.total_rows = parse_ref(last).1;
                        }
                    }
                    "sheetFormatPr" => {
                        if let Some(h) = attr(e, "defaultRowHeight")
                            .and_then(|v| v.parse::<f32>().ok())
                            .filter(|v| v.is_finite() && *v > 0.0)
                        {
                            default_row_height = h.clamp(1.0, 409.0);
                        }
                    }
                    "cols" => in_cols = !empty,
                    "col" if in_cols => {
                        let min = attr(e, "min").and_then(|v| v.parse::<u32>().ok());
                        let max = attr(e, "max").and_then(|v| v.parse::<u32>().ok());
                        let width = attr(e, "width")
                            .and_then(|v| v.parse::<f32>().ok())
                            .filter(|v| v.is_finite() && *v >= 0.0)
                            .map(|v| v.min(255.0));
                        let hidden = is_true(&attr(e, "hidden"));
                        if let (Some(min), Some(max)) = (min, max)
                            && min >= 1
                            && min <= SHEET_COLS
                        {
                            let last = max.min(SHEET_COLS);
                            for c in min..=last {
                                col_info.insert(c - 1, ColInfo { width, hidden });
                            }
                        }
                    }
                    "row" => {
                        row = attr(e, "r").and_then(|r| r.parse().ok()).unwrap_or(row + 1);
                        col = 0;
                        if row > 0 && row <= SHEET_ROWS {
                            let height = attr(e, "ht")
                                .and_then(|v| v.parse::<f32>().ok())
                                .filter(|v| v.is_finite() && *v > 0.0)
                                .map_or(default_row_height, |v| v.clamp(1.0, 409.0));
                            row_info.insert(
                                row,
                                RowInfo {
                                    height,
                                    hidden: is_true(&attr(e, "hidden")),
                                },
                            );
                        }
                        if row > SHEET_ROWS {
                            sheet.more_rows = true;
                        }
                    }
                    "c" => {
                        let (c, r) = attr(e, "r").map_or((None, None), |r| parse_ref(&r));
                        col = c.unwrap_or(col + 1);
                        let at_row = r.unwrap_or(row);
                        if col > SHEET_COLS {
                            sheet.more_cols = true;
                            cell = None;
                        } else if at_row <= SHEET_ROWS && at_row > 0 {
                            let style_attr = attr(e, "s");
                            let explicit_style = style_attr.is_some();
                            let pending = Pending {
                                row: at_row,
                                col,
                                kind: attr(e, "t"),
                                style: style_attr.and_then(|s| s.parse().ok()).unwrap_or(0),
                                explicit_style,
                                value: String::new(),
                                inline: String::new(),
                            };
                            if empty {
                                finish(pending, &mut cells);
                            } else {
                                cell = Some(pending);
                            }
                        }
                    }
                    "v" if !empty => in_v = cell.is_some(),
                    "is" if !empty => in_is = cell.is_some(),
                    "t" if in_is && !empty => in_t = true,
                    "rPh" if !empty => skip = 1,
                    "mergeCell" => {
                        if merges.len() < MAX_MERGES
                            && let Some(merge) = attr(e, "ref").as_deref().and_then(parse_merge)
                        {
                            merges.push(merge);
                        }
                    }
                    "drawing" if !empty || drawing.is_none() => {
                        if let Some(id) = rel_attr(e) {
                            drawing = Some(id);
                        }
                    }
                    _ => {}
                }
            }
            Event::End(e) => match e.local_name().as_ref() {
                "v" => in_v = false,
                "is" => in_is = false,
                "t" => in_t = false,
                "cols" => in_cols = false,
                "c" => {
                    if let Some(pending) = cell.take() {
                        finish(pending, &mut cells);
                    }
                }
                _ => {}
            },
            _ => {
                if let Some(pending) = cell.as_mut()
                    && (in_v || in_t)
                    && let Some(text) = event_text(&event)
                {
                    let target = if in_t {
                        &mut pending.inline
                    } else {
                        &mut pending.value
                    };
                    push_capped(target, &text, MAX_CELL);
                }
            }
        }
    }
    Ok(ParsedSheet {
        cells,
        merges,
        row_info,
        col_info,
        drawing,
        default_row_height,
    })
}

fn is_true(value: &Option<String>) -> bool {
    value
        .as_deref()
        .is_some_and(|v| matches!(v, "1" | "true" | "TRUE" | "on"))
}

/// The shared strings with the given indices.
fn parse_shared_strings(
    part: &Part,
    wanted: &BTreeSet<usize>,
) -> Result<HashMap<usize, String>, OfficeError> {
    let mut found = HashMap::new();
    let Some(&last) = wanted.last() else {
        return Ok(found);
    };
    let mut ix = 0_usize;
    let mut current: Option<String> = None;
    let mut in_t = false;
    let mut skip = 0_usize;
    let mut xml = Xml::new(part);
    while let Some(event) = xml.next()? {
        if skip > 0 {
            match event {
                Event::Start(_) => skip += 1,
                Event::End(_) => skip -= 1,
                _ => {}
            }
            continue;
        }
        match &event {
            Event::Start(e) => match e.local_name().as_ref() {
                "si" => current = Some(String::new()),
                "t" => in_t = current.is_some(),
                "rPh" => skip = 1,
                _ => {}
            },
            Event::Empty(e) if e.local_name().as_ref() == "si" => {
                ix += 1;
            }
            Event::End(e) => match e.local_name().as_ref() {
                "t" => in_t = false,
                "si" => {
                    if let Some(text) = current.take()
                        && wanted.contains(&ix)
                    {
                        found.insert(ix, text);
                    }
                    if ix >= last {
                        break;
                    }
                    ix += 1;
                }
                _ => {}
            },
            _ if in_t => {
                if let (Some(current), Some(text)) = (current.as_mut(), event_text(&event)) {
                    push_capped(current, &text, MAX_CELL);
                }
            }
            _ => {}
        }
    }
    Ok(found)
}

/// One picture anchor read from a drawing part, before its image part is loaded.
struct RawDrawingImage {
    anchor: Anchor,
    rel: String,
}

/// Largest anchor coordinate/size kept, in EMU (about 105 000 px).
const MAX_ANCHOR_EMU: i64 = 1_000_000_000;

fn clamp_emu(value: i64) -> i64 {
    value.clamp(-MAX_ANCHOR_EMU, MAX_ANCHOR_EMU)
}

fn clamp_extent(value: i64) -> i64 {
    value.clamp(0, MAX_ANCHOR_EMU)
}

/// Pictures anchored in a worksheet drawing (`xl/drawings/drawingN.xml`).
#[allow(clippy::too_many_lines, reason = "one pass over the drawing XML")]
fn parse_drawing(part: &Part) -> Result<Vec<RawDrawingImage>, OfficeError> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum AnchorKind {
        TwoCell,
        OneCell,
        Absolute,
    }
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum CoordTarget {
        From,
        To,
    }
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum CoordField {
        Col,
        ColOff,
        Row,
        RowOff,
    }
    #[derive(Default)]
    struct Coord {
        col: Option<i64>,
        col_off: Option<i64>,
        row: Option<i64>,
        row_off: Option<i64>,
    }
    struct AnchorBuild {
        kind: AnchorKind,
        from: Coord,
        to: Coord,
        pos: Option<(i64, i64)>,
        ext: Option<(i64, i64)>,
        rel: Option<String>,
        in_chart: bool,
    }
    let mut out = Vec::new();
    let mut depth = 0_usize;
    let mut anchor: Option<AnchorBuild> = None;
    let mut coord_target: Option<CoordTarget> = None;
    let mut active_field: Option<(CoordTarget, CoordField)> = None;
    let mut coord_text = String::new();
    let set_coord =
        |anchor: &mut AnchorBuild, target: CoordTarget, field: CoordField, value: i64| {
            let coord = match target {
                CoordTarget::From => &mut anchor.from,
                CoordTarget::To => &mut anchor.to,
            };
            match field {
                CoordField::Col => coord.col = Some(value),
                CoordField::ColOff => coord.col_off = Some(value),
                CoordField::Row => coord.row = Some(value),
                CoordField::RowOff => coord.row_off = Some(value),
            }
        };
    let mut xml = Xml::new(part);
    loop {
        let event = match xml.next() {
            Ok(Some(event)) => event,
            Ok(None) => break,
            Err(_) => break, // a broken drawing only loses its pictures
        };
        match &event {
            Event::Start(e) => {
                depth += 1;
                let name = e.local_name();
                let name = name.as_ref();
                if depth == 2 {
                    let kind = match name {
                        "twoCellAnchor" => Some(AnchorKind::TwoCell),
                        "oneCellAnchor" => Some(AnchorKind::OneCell),
                        "absoluteAnchor" => Some(AnchorKind::Absolute),
                        _ => None,
                    };
                    if let Some(kind) = kind {
                        anchor = Some(AnchorBuild {
                            kind,
                            from: Coord::default(),
                            to: Coord::default(),
                            pos: None,
                            ext: None,
                            rel: None,
                            in_chart: false,
                        });
                        coord_target = None;
                        active_field = None;
                    }
                } else if let Some(a) = anchor.as_mut() {
                    match name {
                        "from" if depth == 3 => coord_target = Some(CoordTarget::From),
                        "to" if depth == 3 => coord_target = Some(CoordTarget::To),
                        "pos" if depth == 3 => {
                            if let (Some(x), Some(y)) = (
                                attr(e, "x").and_then(|v| v.parse::<i64>().ok()),
                                attr(e, "y").and_then(|v| v.parse::<i64>().ok()),
                            ) {
                                a.pos = Some((clamp_emu(x), clamp_emu(y)));
                            }
                        }
                        "ext" if depth == 3 => {
                            if let (Some(cx), Some(cy)) = (
                                attr(e, "cx").and_then(|v| v.parse::<i64>().ok()),
                                attr(e, "cy").and_then(|v| v.parse::<i64>().ok()),
                            ) {
                                a.ext = Some((clamp_extent(cx), clamp_extent(cy)));
                            }
                        }
                        "graphicFrame" if depth == 3 => a.in_chart = true,
                        "col" | "colOff" | "row" | "rowOff" if depth == 4 => {
                            if let Some(target) = coord_target {
                                let field = match name {
                                    "col" => CoordField::Col,
                                    "colOff" => CoordField::ColOff,
                                    "row" => CoordField::Row,
                                    _ => CoordField::RowOff,
                                };
                                active_field = Some((target, field));
                                coord_text.clear();
                            }
                        }
                        "blip" if !a.in_chart && a.rel.is_none() => {
                            if let Some(rel) = attr(e, "embed") {
                                a.rel = Some(rel);
                            }
                        }
                        _ => {}
                    }
                }
            }
            Event::Empty(e) => {
                let name = e.local_name();
                let name = name.as_ref();
                let child_depth = depth + 1;
                if let Some(a) = anchor.as_mut() {
                    match name {
                        "pos" if child_depth == 3 => {
                            if let (Some(x), Some(y)) = (
                                attr(e, "x").and_then(|v| v.parse::<i64>().ok()),
                                attr(e, "y").and_then(|v| v.parse::<i64>().ok()),
                            ) {
                                a.pos = Some((clamp_emu(x), clamp_emu(y)));
                            }
                        }
                        "ext" if child_depth == 3 => {
                            if let (Some(cx), Some(cy)) = (
                                attr(e, "cx").and_then(|v| v.parse::<i64>().ok()),
                                attr(e, "cy").and_then(|v| v.parse::<i64>().ok()),
                            ) {
                                a.ext = Some((clamp_extent(cx), clamp_extent(cy)));
                            }
                        }
                        "col" | "colOff" | "row" | "rowOff" if child_depth == 4 => {
                            if let Some(target) = coord_target {
                                let field = match name {
                                    "col" => CoordField::Col,
                                    "colOff" => CoordField::ColOff,
                                    "row" => CoordField::Row,
                                    _ => CoordField::RowOff,
                                };
                                set_coord(a, target, field, 0);
                            }
                        }
                        "blip" if !a.in_chart && a.rel.is_none() => {
                            if let Some(rel) = attr(e, "embed") {
                                a.rel = Some(rel);
                            }
                        }
                        _ => {}
                    }
                }
            }
            Event::End(e) => {
                let name = e.local_name();
                let name = name.as_ref();
                if let Some((target, field)) = active_field.take() {
                    let value = coord_text.trim().parse::<i64>().unwrap_or(0);
                    if let Some(a) = anchor.as_mut() {
                        set_coord(a, target, field, clamp_emu(value));
                    }
                    coord_text.clear();
                }
                if let Some(a) = anchor.as_mut() {
                    match name {
                        "from" | "to" if depth == 3 => coord_target = None,
                        "graphicFrame" if depth == 3 => a.in_chart = false,
                        _ => {}
                    }
                }
                if depth == 2
                    && matches!(name, "twoCellAnchor" | "oneCellAnchor" | "absoluteAnchor")
                    && let Some(b) = anchor.take()
                    && let Some(rel) = b.rel
                {
                    let anchor = match b.kind {
                        AnchorKind::TwoCell => Some(Anchor::TwoCell {
                            from_row: coord_u32(b.from.row),
                            from_col: coord_u32(b.from.col),
                            from_row_off: clamp_emu(b.from.row_off.unwrap_or(0)),
                            from_col_off: clamp_emu(b.from.col_off.unwrap_or(0)),
                            to_row: coord_u32(b.to.row),
                            to_col: coord_u32(b.to.col),
                            to_row_off: clamp_emu(b.to.row_off.unwrap_or(0)),
                            to_col_off: clamp_emu(b.to.col_off.unwrap_or(0)),
                        }),
                        AnchorKind::OneCell => match (b.ext, b.from.row, b.from.col) {
                            (Some((width, height)), Some(row), Some(col))
                                if width > 0 && height > 0 =>
                            {
                                Some(Anchor::OneCell {
                                    row: coord_u32(Some(row)),
                                    col: coord_u32(Some(col)),
                                    row_off: clamp_emu(b.from.row_off.unwrap_or(0)),
                                    col_off: clamp_emu(b.from.col_off.unwrap_or(0)),
                                    width,
                                    height,
                                })
                            }
                            _ => None,
                        },
                        AnchorKind::Absolute => match (b.pos, b.ext) {
                            (Some((x, y)), Some((width, height))) if width > 0 && height > 0 => {
                                Some(Anchor::Absolute {
                                    x,
                                    y,
                                    width,
                                    height,
                                })
                            }
                            _ => None,
                        },
                    };
                    if let Some(anchor) = anchor {
                        out.push(RawDrawingImage { anchor, rel });
                    }
                }
                depth = depth.saturating_sub(1);
            }
            _ => {
                if active_field.is_some()
                    && let Some(text) = event_text(&event)
                {
                    coord_text.push_str(&text);
                }
            }
        }
    }
    Ok(out)
}

fn coord_u32(value: Option<i64>) -> u32 {
    u32::try_from(value.unwrap_or(0).clamp(0, 1_000_000)).unwrap_or(0)
}

/// One sheet entry of `workbook.xml`.
struct SheetRef {
    name: String,
    rel: String,
    hidden: bool,
}

/// Reads a workbook's sheet names and the cells of visible sheet `index` (the first if out of
/// range).
#[allow(
    clippy::too_many_lines,
    reason = "One pass: sheet list, the sheet's cells, then only the styles, shared strings and pictures it uses"
)]
pub fn read_workbook(reader: impl Read + Seek, index: usize) -> Result<Workbook, OfficeError> {
    let mut pkg = Package::open(reader)?;
    let main = pkg.main_part("xl/workbook.xml")?;
    let part = pkg.read(&main, MAX_META)?.ok_or(OfficeError::Malformed)?;
    let mut sheet_refs = Vec::new();
    let mut date1904 = false;
    let mut xml = Xml::new(&part);
    while let Some(event) = xml.next()? {
        let (Event::Start(e) | Event::Empty(e)) = event else {
            continue;
        };
        match e.local_name().as_ref() {
            "sheet" => {
                if let (Some(name), Some(rel)) = (attr(&e, "name"), attr(&e, "id")) {
                    let hidden = attr(&e, "state").is_some_and(|s| s != "visible");
                    sheet_refs.push(SheetRef { name, rel, hidden });
                }
            }
            "workbookPr" => {
                date1904 = attr(&e, "date1904").is_some_and(|v| v == "1" || v == "true");
            }
            _ => {}
        }
    }
    if sheet_refs.iter().any(|s| !s.hidden) {
        sheet_refs.retain(|s| !s.hidden);
    }
    let mut book = Workbook {
        names: sheet_refs.iter().map(|s| s.name.clone()).collect(),
        index: index.min(sheet_refs.len().saturating_sub(1)),
        sheet: Sheet::default(),
    };
    let Some(sheet_ref) = sheet_refs.get(book.index) else {
        return Ok(book);
    };
    let rels = pkg.rels(&main)?;
    let Some(target) = rels.iter().find(|r| r.id == sheet_ref.rel) else {
        return Ok(book);
    };
    let target = target.target.clone();
    let Some(part) = pkg.read(&target, MAX_PART)? else {
        return Ok(book);
    };
    let mut sheet = Sheet {
        truncated: part.truncated,
        ..Sheet::default()
    };
    let parsed = parse_sheet(&part, &mut sheet)?;
    drop(part);
    let theme_palette = rel_of(&rels, "/theme").map_or(DEFAULT_THEME, |theme| {
        pkg.read(&theme, MAX_META)
            .ok()
            .flatten()
            .filter(|part| !part.truncated)
            .map_or(DEFAULT_THEME, |part| parse_theme(&part))
    });
    let styles = match rel_of(&rels, "/styles") {
        Some(styles) => pkg
            .read(&styles, MAX_STYLES)?
            .and_then(|part| parse_styles_xml(&part, &theme_palette).ok())
            .unwrap_or_default(),
        None => Vec::new(),
    };
    let wanted: BTreeSet<usize> = parsed
        .cells
        .iter()
        .filter_map(|c| match c.value {
            RawValue::Shared(ix) => Some(ix),
            _ => None,
        })
        .collect();
    let mut shared = HashMap::new();
    if !wanted.is_empty()
        && let Some(sst) = rel_of(&rels, "/sharedStrings")
        && let Some(part) = pkg.read(&sst, MAX_PART)?
    {
        sheet.truncated |= part.truncated;
        shared = parse_shared_strings(&part, &wanted)?;
    }
    // Dense grid up to the last used row and column (including merges and pictures).
    let mut grid: BTreeMap<u32, BTreeMap<u32, Cell>> = BTreeMap::new();
    for raw in parsed.cells {
        let xf = styles.get(raw.style);
        let format = xf.map_or_else(|| Format::General, |xf| xf.format.clone());
        let style = xf.map_or_else(CellStyle::default, |xf| xf.style.clone());
        let (text, numeric) = match raw.value {
            RawValue::Number(value) => (format_number(&value, &format, date1904), true),
            RawValue::Shared(ix) => (shared.get(&ix).cloned().unwrap_or_default(), false),
            RawValue::Text(text) => (text, false),
            RawValue::Empty => (String::new(), false),
        };
        let text = text.replace(['\r', '\n', '\t'], " ");
        if text.is_empty() && style == CellStyle::default() {
            continue;
        }
        grid.entry(raw.row).or_default().insert(
            raw.col,
            Cell {
                text,
                numeric,
                style,
            },
        );
    }
    let mut last_row = grid.keys().next_back().copied().unwrap_or(0);
    let mut last_col = grid
        .values()
        .filter_map(|r| r.keys().next_back().copied())
        .max()
        .unwrap_or(0);
    for merge in &parsed.merges {
        last_row = last_row.max(merge.row + merge.rows).min(SHEET_ROWS);
        last_col = last_col.max(merge.col + merge.cols).min(SHEET_COLS);
    }
    // Load drawing pictures (optional: a broken drawing only loses its pictures).
    let mut images = Vec::new();
    if let Some(drawing_rel) = parsed.drawing.as_deref()
        && let Ok(sheet_rels) = pkg.rels(&target)
        && let Some(drawing_target) = sheet_rels
            .iter()
            .find(|r| r.id == drawing_rel && r.kind.ends_with("/drawing"))
            .map(|r| r.target.clone())
        && let Ok(Some(drawing_part)) = pkg.read(&drawing_target, MAX_DRAWING)
        && let Ok(raw_images) = parse_drawing(&drawing_part)
    {
        let drawing_rels = pkg.rels(&drawing_target).unwrap_or_default();
        let mut loader = ImageLoader::new();
        for raw in raw_images {
            let Some(image_target) = drawing_rels
                .iter()
                .find(|r| r.id == raw.rel)
                .map(|r| r.target.clone())
            else {
                continue;
            };
            if let Some(picture) = loader.load(&mut pkg, &image_target) {
                images.push(SheetImage {
                    anchor: raw.anchor,
                    picture,
                });
            }
        }
    }
    for image in &images {
        match image.anchor {
            Anchor::TwoCell { to_row, to_col, .. } => {
                last_row = last_row.max(to_row.saturating_add(1)).min(SHEET_ROWS);
                last_col = last_col.max(to_col.saturating_add(1)).min(SHEET_COLS);
            }
            Anchor::OneCell { row, col, .. } => {
                last_row = last_row.max(row.saturating_add(1)).min(SHEET_ROWS);
                last_col = last_col.max(col.saturating_add(1)).min(SHEET_COLS);
            }
            Anchor::Absolute {
                x,
                y,
                width,
                height,
            } => {
                // Approximate the grid extent from default cell sizes (64 x 20 px).
                let max_col = u32::try_from(x.max(0) + width.max(0))
                    .unwrap_or(SHEET_COLS)
                    .div_ceil(609_600);
                let max_row = u32::try_from(y.max(0) + height.max(0))
                    .unwrap_or(SHEET_ROWS)
                    .div_ceil(190_500);
                last_col = last_col.max(max_col).min(SHEET_COLS);
                last_row = last_row.max(max_row).min(SHEET_ROWS);
            }
        }
    }
    let width = usize::try_from(last_col).unwrap_or(0);
    sheet.rows = (1..=last_row)
        .map(|r| {
            let mut row = vec![Cell::default(); width];
            if let Some(cells) = grid.remove(&r) {
                for (c, cell) in cells {
                    if let Some(slot) = usize::try_from(c - 1).ok().and_then(|c| row.get_mut(c)) {
                        *slot = cell;
                    }
                }
            }
            row
        })
        .collect();
    sheet.row_info = (1..=last_row)
        .map(|r| {
            parsed.row_info.get(&r).copied().unwrap_or(RowInfo {
                height: parsed.default_row_height,
                hidden: false,
            })
        })
        .collect();
    sheet.col_info = (0..last_col)
        .map(|c| parsed.col_info.get(&c).copied().unwrap_or_default())
        .collect();
    sheet.merges = parsed.merges;
    sheet.images = images;
    book.sheet = sheet;
    Ok(book)
}

/// Decompressed bytes a legacy workbook (`.ods`/`.xlsb` zip) may hold in total.
const MAX_LEGACY_UNPACKED: u64 = 64 * 1024 * 1024;

/// Rejects zip-based legacy workbooks whose declared parts would expand past the preview cap.
fn preflight_legacy_zip(bytes: &[u8]) -> Result<(), OfficeError> {
    let mut zip =
        zip::ZipArchive::new(io::Cursor::new(bytes)).map_err(|_| OfficeError::Malformed)?;
    if zip.len() > MAX_PARTS {
        return Err(OfficeError::Malformed);
    }
    let mut total = 0_u64;
    for i in 0..zip.len() {
        let Ok(file) = zip.by_index_raw(i) else {
            return Err(OfficeError::Malformed);
        };
        let size = file.size();
        if size > MAX_LEGACY_UNPACKED {
            return Err(OfficeError::TooLarge);
        }
        total = total.saturating_add(size);
        if total > MAX_LEGACY_UNPACKED {
            return Err(OfficeError::TooLarge);
        }
    }
    Ok(())
}

/// Reads an old spreadsheet (`.xls`, `.xlsb`, `.ods`) with `calamine`: visible sheet names and
/// the values of sheet `index`. Formatting and pictures aren't read for these formats.
pub fn read_legacy_workbook(
    reader: impl Read + Seek,
    index: usize,
) -> Result<Workbook, OfficeError> {
    let mut reader = reader;
    let len = reader.seek(SeekFrom::End(0))?;
    if len > MAX_FILE {
        return Err(OfficeError::TooLarge);
    }
    reader.seek(SeekFrom::Start(0))?;
    let mut bytes = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
    reader
        .take(MAX_FILE + 1)
        .read_to_end(&mut bytes)
        .map_err(OfficeError::Io)?;
    if bytes.len() as u64 > MAX_FILE {
        return Err(OfficeError::TooLarge);
    }
    if bytes.is_empty() {
        return Err(OfficeError::Malformed);
    }
    let is_ole = bytes.starts_with(&OLE_MAGIC);
    if bytes.starts_with(b"PK") {
        preflight_legacy_zip(&bytes)?;
    }
    use calamine::{Data, Reader as _, SheetVisible};
    let mut sheets = calamine::open_workbook_auto_from_rs(io::Cursor::new(bytes.as_slice()))
        .map_err(|e| {
            log::debug!("office: legacy workbook unreadable: {e:?}");
            let protected = is_ole
                || matches!(
                    e,
                    calamine::Error::Ods(calamine::OdsError::Password)
                        | calamine::Error::Xls(calamine::XlsError::Password)
                        | calamine::Error::Xlsb(calamine::XlsbError::Password)
                        | calamine::Error::Xlsx(calamine::XlsxError::Password)
                );
            if protected {
                OfficeError::Protected
            } else {
                OfficeError::Malformed
            }
        })?;
    let mut refs: Vec<(String, bool)> = sheets
        .sheets_metadata()
        .iter()
        .map(|s| (s.name.clone(), s.visible == SheetVisible::Visible))
        .collect();
    if refs.iter().any(|(_, visible)| *visible) {
        refs.retain(|(_, visible)| *visible);
    }
    let mut book = Workbook {
        names: refs.iter().map(|(name, _)| name.clone()).collect(),
        index: index.min(refs.len().saturating_sub(1)),
        sheet: Sheet::default(),
    };
    let Some((name, _)) = refs.get(book.index) else {
        return Ok(book);
    };
    let range = match sheets.worksheet_range(name) {
        Ok(range) => range,
        Err(e) => {
            log::debug!("office: legacy sheet unreadable: {e:?}");
            return Ok(book);
        }
    };
    let mut sheet = Sheet::default();
    let start_row = range.start().map_or(0, |(r, _)| r);
    let start_col = range.start().map_or(0, |(_, c)| c);
    if let Some((end_row, end_col)) = range.end() {
        sheet.total_rows = Some(end_row.saturating_add(1));
        if end_row >= SHEET_ROWS {
            sheet.more_rows = true;
        }
        if end_col >= SHEET_COLS {
            sheet.more_cols = true;
        }
    }
    let mut grid: BTreeMap<u32, BTreeMap<u32, Cell>> = BTreeMap::new();
    let mut last_row = 0_u32;
    let mut last_col = 0_u32;
    for (ri, row) in range.rows().enumerate() {
        let row0 = start_row.saturating_add(u32::try_from(ri).unwrap_or(u32::MAX));
        if row0 >= SHEET_ROWS {
            sheet.more_rows = true;
            break;
        }
        for (ci, data) in row.iter().enumerate() {
            let col0 = start_col.saturating_add(u32::try_from(ci).unwrap_or(u32::MAX));
            if col0 >= SHEET_COLS {
                sheet.more_cols = true;
                continue;
            }
            let (text, numeric) = match data {
                Data::Empty => continue,
                Data::Int(v) => (v.to_string(), true),
                Data::Float(v) => (v.to_string(), true),
                Data::String(s) => (s.clone(), false),
                Data::Bool(v) => (v.to_string().to_uppercase(), false),
                Data::DateTime(dt) => {
                    let serial = dt.as_f64();
                    let raw = serial.to_string();
                    if dt.is_duration() || !dt.is_datetime() {
                        (raw, true)
                    } else {
                        let time = serial.fract().abs() > 1e-9;
                        let date = serial >= 1.0;
                        let format = Format::Date {
                            date,
                            time,
                            seconds: time,
                        };
                        (format_number(&raw, &format, false), true)
                    }
                }
                Data::DateTimeIso(s) | Data::DurationIso(s) => (s.clone(), false),
                Data::Error(e) => (e.to_string(), false),
            };
            let text = text.replace(['\r', '\n', '\t'], " ");
            if text.is_empty() {
                continue;
            }
            let mut text = text;
            if text.chars().count() > MAX_CELL {
                text = text.chars().take(MAX_CELL).collect();
            }
            last_row = last_row.max(row0 + 1);
            last_col = last_col.max(col0 + 1);
            grid.entry(row0).or_default().insert(
                col0,
                Cell {
                    text,
                    numeric,
                    style: CellStyle::default(),
                },
            );
        }
    }
    let width = usize::try_from(last_col).unwrap_or(0);
    sheet.rows = (0..last_row)
        .map(|r| {
            let mut row = vec![Cell::default(); width];
            if let Some(cells) = grid.remove(&r) {
                for (c, cell) in cells {
                    if let Some(slot) = usize::try_from(c).ok().and_then(|c| row.get_mut(c)) {
                        *slot = cell;
                    }
                }
            }
            row
        })
        .collect();
    sheet.row_info = vec![RowInfo::default(); sheet.rows.len()];
    sheet.col_info = vec![ColInfo::default(); width];
    book.sheet = sheet;
    Ok(book)
}

// ───────────────────────── Presentations ─────────────────────────

/// One slide's text and pictures.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Slide {
    /// The title placeholder's text (empty without one)
    pub title: String,
    /// Other text paragraphs with their indent level (0 outermost)
    pub lines: Vec<(u8, String)>,
    /// Pictures embedded in the slide
    pub images: Vec<Picture>,
}

/// What a presentation preview shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Presentation {
    /// Slides in show order (at most [`MAX_SLIDES`])
    pub slides: Vec<Slide>,
    /// Slides in the presentation
    pub count: usize,
    /// The embedded thumbnail (usually a JPEG of the first slide)
    pub thumbnail: Option<Vec<u8>>,
    /// Some slides or text weren't read (caps)
    pub truncated: bool,
}

/// Text and pictures of one slide part.
fn parse_slide(
    part: &Part,
    images: &HashMap<String, Picture>,
) -> Result<(Slide, bool), OfficeError> {
    struct Shape {
        title: bool,
        paras: Vec<(u8, String)>,
    }
    let mut slide = Slide::default();
    let mut seen_images: HashSet<String> = HashSet::new();
    let mut shape: Option<Shape> = None;
    let mut paragraph: Option<(u8, String)> = None;
    let mut in_t = false;
    let mut skip = 0_usize;
    let mut full = false;
    let mut xml = Xml::new(part);
    let mut add = |slide: &mut Slide, lines: Vec<(u8, String)>, title: bool| {
        if title && slide.title.is_empty() {
            let text: Vec<String> = lines.into_iter().map(|(_, t)| t).collect();
            slide.title = text.join(" ").replace('\n', " ");
            return;
        }
        for line in lines {
            if slide.lines.len() >= MAX_SLIDE_LINES {
                full = true;
                return;
            }
            slide.lines.push(line);
        }
    };
    while let Some(event) = xml.next()? {
        if skip > 0 {
            match event {
                Event::Start(_) => skip += 1,
                Event::End(_) => skip -= 1,
                _ => {}
            }
            continue;
        }
        match &event {
            Event::Start(e) | Event::Empty(e) => {
                let empty = matches!(event, Event::Empty(_));
                match e.local_name().as_ref() {
                    "sp" if !empty => {
                        shape = Some(Shape {
                            title: false,
                            paras: Vec::new(),
                        });
                    }
                    "ph" => {
                        if let Some(shape) = shape.as_mut() {
                            shape.title =
                                matches!(attr(e, "type").as_deref(), Some("title" | "ctrTitle"));
                        }
                    }
                    "p" if !empty => paragraph = Some((0, String::new())),
                    "pPr" => {
                        if let Some(paragraph) = paragraph.as_mut() {
                            paragraph.0 = attr(e, "lvl")
                                .and_then(|l| l.parse::<u8>().ok())
                                .unwrap_or(0)
                                .min(8);
                        }
                    }
                    "t" if !empty => in_t = paragraph.is_some(),
                    "br" => {
                        if let Some(paragraph) = paragraph.as_mut() {
                            paragraph.1.push('\n');
                        }
                    }
                    "blip" => {
                        if let Some(id) = attr(e, "embed")
                            && seen_images.insert(id.clone())
                            && let Some(pic) = images.get(&id)
                        {
                            slide.images.push(pic.clone());
                        }
                    }
                    "Fallback" if !empty => skip = 1,
                    _ => {}
                }
            }
            Event::End(e) => match e.local_name().as_ref() {
                "t" => in_t = false,
                "p" => {
                    if let Some((level, text)) = paragraph.take() {
                        let text = text.trim().to_owned();
                        if !text.is_empty() {
                            match shape.as_mut() {
                                Some(shape) => shape.paras.push((level, text)),
                                None => add(&mut slide, vec![(level, text)], false),
                            }
                        }
                    }
                }
                "sp" => {
                    if let Some(shape) = shape.take() {
                        add(&mut slide, shape.paras, shape.title);
                    }
                }
                _ => {}
            },
            _ if in_t => {
                if let (Some(paragraph), Some(text)) = (paragraph.as_mut(), event_text(&event)) {
                    push_capped(&mut paragraph.1, &text, MAX_CELL * 4);
                }
            }
            _ => {}
        }
    }
    Ok((slide, full))
}

/// Reads a presentation's slide text (in show order) and its embedded thumbnail.
pub fn read_presentation(reader: impl Read + Seek) -> Result<Presentation, OfficeError> {
    let mut pkg = Package::open(reader)?;
    let root = pkg.rels("")?;
    let main = rel_of(&root, "/officeDocument").unwrap_or_else(|| "ppt/presentation.xml".into());
    let thumb = rel_of(&root, "/thumbnail").unwrap_or_else(|| "docProps/thumbnail.jpeg".into());
    let thumbnail = pkg
        .read(&thumb, MAX_THUMBNAIL)?
        .filter(|p| !p.truncated)
        .map(|p| p.bytes);
    let part = pkg.read(&main, MAX_META)?.ok_or(OfficeError::Malformed)?;
    let mut ids = Vec::new();
    let mut xml = Xml::new(&part);
    while let Some(event) = xml.next()? {
        if let Event::Start(e) | Event::Empty(e) = event
            && e.local_name().as_ref() == "sldId"
            && let Some(rel) = rel_attr(&e)
        {
            ids.push(rel);
        }
    }
    let rels = pkg.rels(&main)?;
    let mut deck = Presentation {
        count: ids.len(),
        thumbnail,
        truncated: part.truncated || ids.len() > MAX_SLIDES,
        ..Presentation::default()
    };
    let mut budget = MAX_SLIDES_TOTAL;
    let mut loader = ImageLoader::new();
    for id in ids.iter().take(MAX_SLIDES) {
        let Some(target) = rels.iter().find(|r| r.id == *id) else {
            deck.slides.push(Slide::default());
            continue;
        };
        let target = target.target.clone();
        let slide_rels = pkg.rels(&target).unwrap_or_default();
        let images = image_map(&mut pkg, &slide_rels, &mut loader);
        let Some(part) = pkg.read(&target, MAX_SLIDE.min(budget))? else {
            deck.slides.push(Slide::default());
            continue;
        };
        budget = budget.saturating_sub(part.bytes.len() as u64);
        let (slide, full) = parse_slide(&part, &images)?;
        deck.truncated |= full || part.truncated;
        deck.slides.push(slide);
        if budget == 0 {
            deck.truncated = true;
            break;
        }
    }
    Ok(deck)
}

/// The relationship id of a `<p:sldId id="256" r:id="rId2"/>` (the `id` attribute with a prefix).
fn rel_attr(e: &BytesStart) -> Option<String> {
    let mut attrs = e.attributes();
    attrs.with_checks(false);
    attrs
        .flatten()
        .find(|a| a.key.local_name().as_ref() == "id" && a.key.prefix().is_some())
        .and_then(|a| {
            a.normalized_value(XmlVersion::Implicit1_0)
                .ok()
                .map(Cow::into_owned)
        })
}

// ───────────────────────── Text search ─────────────────────────

/// Decompressed bytes a text search reads from one package, over all its parts.
const SEARCH_BUDGET: u64 = 64 * 1024 * 1024;
/// Decompressed bytes a text search reads from one part.
const SEARCH_PART: u64 = 16 * 1024 * 1024;
/// Bytes a line of text grows to before it is checked in pieces.
const SEARCH_LINE: usize = 64 * 1024;
/// XML events between two polls of the stop check.
const STOP_EVERY: u32 = 2048;

/// Which elements of one kind of part hold searchable text.
struct TextSpec {
    /// The element whose text is one line: a paragraph, a shared string, a cell
    line: &'static str,
    /// Elements holding text
    text: &'static [&'static str],
    /// Empty elements that stand for a space (tabs, line breaks)
    space: &'static [&'static str],
    /// Subtrees skipped (phonetic guides, fallback copies of the same text)
    skip: &'static [&'static str],
    /// Lines whose text isn't text: a cell holding a shared-string index
    shared_index: bool,
}

/// Paragraphs of WordprocessingML (and DrawingML text boxes inside it).
const WORD_TEXT: TextSpec = TextSpec {
    line: "p",
    text: &["t"],
    space: &["tab", "br", "cr"],
    skip: &["Fallback"],
    shared_index: false,
};
/// Paragraphs of a slide.
const SLIDE_TEXT: TextSpec = TextSpec {
    line: "p",
    text: &["t"],
    space: &["br", "tab"],
    skip: &["Fallback"],
    shared_index: false,
};
/// Entries of the shared string table.
const SHARED_TEXT: TextSpec = TextSpec {
    line: "si",
    text: &["t"],
    space: &[],
    skip: &["rPh"],
    shared_index: false,
};
/// Cell values and inline strings of a sheet.
const CELL_TEXT: TextSpec = TextSpec {
    line: "c",
    text: &["v", "t"],
    space: &[],
    skip: &["rPh", "f"],
    shared_index: true,
};

/// Searches the text of an Office Open XML file: a document's paragraphs and table cells (and
/// its headers, footers and notes), a workbook's shared strings and the values of every sheet,
/// a presentation's slides in show order. `found` gets each line until it returns `Some`;
/// `stop` is polled while reading and ends the search with `None`.
///
/// Parts are streamed, never held whole, and each part and all of them together are
/// decompressed only up to a cap, so a zip bomb costs a bounded amount of time and memory.
pub fn search_text<T>(
    reader: impl Read + Seek,
    kind: OfficeKind,
    stop: &mut dyn FnMut() -> bool,
    found: &mut dyn FnMut(&str) -> Option<T>,
) -> Result<Option<T>, OfficeError> {
    if kind == OfficeKind::LegacyWorkbook {
        return Ok(None);
    }
    let mut pkg = Package::open(reader)?;
    let parts: Vec<(String, &TextSpec)> = match kind {
        OfficeKind::LegacyWorkbook => return Ok(None),
        OfficeKind::Document => {
            let main = pkg.main_part("word/document.xml")?;
            let rels = pkg.rels(&main)?;
            let extra = rels.iter().filter(|r| {
                ["/header", "/footer", "/footnotes", "/endnotes"]
                    .iter()
                    .any(|k| r.kind.ends_with(k))
            });
            std::iter::once(main.clone())
                .chain(extra.map(|r| r.target.clone()))
                .map(|p| (p, &WORD_TEXT))
                .collect()
        }
        OfficeKind::Workbook => {
            let main = pkg.main_part("xl/workbook.xml")?;
            let rels = pkg.rels(&main)?;
            // Most text lives in the shared strings, so they go first.
            let shared = rel_of(&rels, "/sharedStrings").map(|p| (p, &SHARED_TEXT));
            let sheets = rels
                .iter()
                .filter(|r| r.kind.ends_with("/worksheet"))
                .map(|r| (r.target.clone(), &CELL_TEXT));
            shared.into_iter().chain(sheets).collect()
        }
        OfficeKind::Presentation => {
            let main = pkg.main_part("ppt/presentation.xml")?;
            let part = pkg.read(&main, MAX_META)?.ok_or(OfficeError::Malformed)?;
            let mut ids = Vec::new();
            let mut xml = Xml::new(&part);
            while let Some(event) = xml.next()? {
                if let Event::Start(e) | Event::Empty(e) = event
                    && e.local_name().as_ref() == "sldId"
                    && let Some(rel) = rel_attr(&e)
                {
                    ids.push(rel);
                }
            }
            let rels = pkg.rels(&main)?;
            ids.iter()
                .filter_map(|id| rels.iter().find(|r| r.id == *id))
                .take(MAX_SLIDES)
                .map(|r| (r.target.clone(), &SLIDE_TEXT))
                .collect()
        }
    };
    let mut budget = SEARCH_BUDGET;
    for (part, spec) in parts {
        if budget == 0 || stop() {
            return Ok(None);
        }
        let Some(ix) = pkg.find(&part) else {
            continue;
        };
        let Ok(file) = pkg.zip.by_index(ix) else {
            continue;
        };
        let cap = budget.min(SEARCH_PART);
        let mut limited = file.take(cap);
        let hit = scan_text(io::BufReader::new(&mut limited), spec, stop, found);
        budget -= cap - limited.limit();
        if hit.is_some() {
            return Ok(hit);
        }
    }
    Ok(None)
}

/// Streams one part's lines of text to `found`. A syntax error (or the budget cutting the part
/// short) ends the part.
fn scan_text<T>(
    src: impl io::BufRead,
    spec: &TextSpec,
    stop: &mut dyn FnMut() -> bool,
    found: &mut dyn FnMut(&str) -> Option<T>,
) -> Option<T> {
    let mut reader = Reader::from_reader(src);
    let mut buf = Vec::new();
    let mut line = String::new();
    // Paragraphs nest (a text box inside a paragraph): the inner one is its own line.
    let mut line_depth = 0_usize;
    let mut text_depth = 0_usize;
    let mut skip = 0_usize;
    let mut shared_index = false;
    let mut events = 0_u32;
    loop {
        buf.clear();
        let event = match reader.read_event_into(&mut buf) {
            Ok(Event::Eof) | Err(_) => break,
            Ok(event) => event,
        };
        events = events.wrapping_add(1);
        if events.is_multiple_of(STOP_EVERY) && stop() {
            return None;
        }
        if skip > 0 {
            match event {
                Event::Start(_) => skip += 1,
                Event::End(_) => skip -= 1,
                _ => {}
            }
            continue;
        }
        match &event {
            Event::Start(e) => {
                let name = e.local_name();
                let name = name.as_ref();
                if spec.skip.contains(&name) {
                    skip = 1;
                } else if name == spec.line {
                    if let Some(hit) = flush_line(&mut line, found) {
                        return Some(hit);
                    }
                    line_depth += 1;
                    shared_index = spec.shared_index && attr(e, "t").as_deref() == Some("s");
                } else if spec.text.contains(&name) {
                    text_depth += 1;
                }
            }
            Event::Empty(e) => {
                if line_depth > 0 && spec.space.contains(&e.local_name().as_ref()) {
                    line.push(' ');
                }
            }
            Event::End(e) => {
                let name = e.local_name();
                let name = name.as_ref();
                if name == spec.line {
                    if let Some(hit) = flush_line(&mut line, found) {
                        return Some(hit);
                    }
                    line_depth = line_depth.saturating_sub(1);
                    shared_index = false;
                } else if spec.text.contains(&name) {
                    text_depth = text_depth.saturating_sub(1);
                }
            }
            _ if line_depth > 0 && text_depth > 0 && !shared_index => {
                if let Some(text) = event_text(&event) {
                    line.push_str(&text);
                    if line.len() > SEARCH_LINE {
                        // A huge paragraph: check it so far, keep a tail for a match across the cut.
                        if let Some(hit) = found(&line) {
                            return Some(hit);
                        }
                        let mut cut = line.len() - 1024;
                        while !line.is_char_boundary(cut) {
                            cut -= 1;
                        }
                        line.drain(..cut);
                    }
                }
            }
            _ => {}
        }
    }
    flush_line(&mut line, found)
}

/// Hands a finished line to `found` and clears it.
fn flush_line<T>(line: &mut String, found: &mut dyn FnMut(&str) -> Option<T>) -> Option<T> {
    let hit = if line.trim().is_empty() {
        None
    } else {
        found(line)
    };
    line.clear();
    hit
}

// ───────────────────────── Test fixtures ─────────────────────────

/// Builds small Office packages for tests (no binary fixtures in the repository).
#[cfg(any(test, feature = "test-support"))]
#[allow(
    clippy::expect_used,
    reason = "test fixtures: a broken fixture should stop the test"
)]
pub mod fixtures {
    use std::fmt::Write as _;
    use std::io::{Cursor, Write as _};

    use zip::write::SimpleFileOptions;

    const W: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
    const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
    const PKG_REL: &str = "http://schemas.openxmlformats.org/package/2006/relationships";

    /// A zip with these parts (deflated).
    pub fn package(parts: &[(&str, &[u8])]) -> Vec<u8> {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        for (name, bytes) in parts {
            zip.start_file(*name, options).expect("start part");
            zip.write_all(bytes).expect("write part");
        }
        zip.finish().expect("finish zip").into_inner()
    }

    /// A relationships part for `(id, type, target)` entries (test fixtures).
    pub fn rels(items: &[(&str, &str, &str)]) -> String {
        let mut out = format!(r#"<?xml version="1.0"?><Relationships xmlns="{PKG_REL}">"#);
        for (id, kind, target) in items {
            let _ = write!(
                out,
                r#"<Relationship Id="{id}" Type="{REL}/{kind}" Target="{target}"/>"#
            );
        }
        out.push_str("</Relationships>");
        out
    }

    /// A `.docx` whose `<w:body>` holds `body`, with Heading1–3 styles (style ids "h1"–"h3", as
    /// localized Word names them by number) and a "ListBullet" style.
    pub fn docx(body: &str) -> Vec<u8> {
        let doc = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="{W}" xmlns:r="{REL}"><w:body>{body}<w:sectPr><w:pgSz w:w="12240"/></w:sectPr></w:body></w:document>"#
        );
        let mut styles = format!(r#"<?xml version="1.0"?><w:styles xmlns:w="{W}">"#);
        for n in 1..=3 {
            let _ = write!(
                styles,
                r#"<w:style w:type="paragraph" w:styleId="h{n}"><w:name w:val="heading {n}"/><w:basedOn w:val="Normal"/><w:pPr><w:outlineLvl w:val="{}"/></w:pPr></w:style>"#,
                n - 1
            );
        }
        styles.push_str(
            r#"<w:style w:type="paragraph" w:styleId="ListBullet"><w:name w:val="List Bullet"/><w:pPr><w:numPr><w:numId w:val="3"/></w:numPr></w:pPr></w:style><w:style w:type="character" w:styleId="h9"><w:name w:val="heading 9 Char"/></w:style></w:styles>"#,
        );
        package(&[
            (
                "_rels/.rels",
                rels(&[("rId1", "officeDocument", "word/document.xml")]).as_bytes(),
            ),
            (
                "word/_rels/document.xml.rels",
                rels(&[("rId1", "styles", "styles.xml")]).as_bytes(),
            ),
            ("word/document.xml", doc.as_bytes()),
            ("word/styles.xml", styles.as_bytes()),
        ])
    }

    /// An `.xlsx` with these sheets (name, `<sheetData>` contents), shared strings and extra
    /// `styles.xml` content (`<numFmts>` and `<cellXfs>`).
    pub fn xlsx(sheets: &[(&str, &str)], shared: &[&str], styles: &str) -> Vec<u8> {
        const S: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
        let mut book = format!(
            r#"<?xml version="1.0"?><workbook xmlns="{S}" xmlns:r="{REL}"><workbookPr/><sheets>"#
        );
        let mut book_rels = vec![
            ("rIdS".to_owned(), "styles", "styles.xml".to_owned()),
            (
                "rIdT".to_owned(),
                "sharedStrings",
                "sharedStrings.xml".to_owned(),
            ),
        ];
        let mut parts: Vec<(String, Vec<u8>)> = Vec::new();
        for (i, (name, data)) in sheets.iter().enumerate() {
            let n = i + 1;
            let _ = write!(
                book,
                r#"<sheet name="{name}" sheetId="{n}" r:id="rId{n}"/>"#
            );
            book_rels.push((
                format!("rId{n}"),
                "worksheet",
                format!("worksheets/sheet{n}.xml"),
            ));
            parts.push((
                format!("xl/worksheets/sheet{n}.xml"),
                format!(
                    r#"<?xml version="1.0"?><worksheet xmlns="{S}"><sheetData>{data}</sheetData></worksheet>"#
                )
                .into_bytes(),
            ));
        }
        book.push_str("</sheets></workbook>");
        let mut sst = format!(r#"<?xml version="1.0"?><sst xmlns="{S}">"#);
        for s in shared {
            let _ = write!(sst, "<si><t>{s}</t></si>");
        }
        sst.push_str("</sst>");
        let styles =
            format!(r#"<?xml version="1.0"?><styleSheet xmlns="{S}">{styles}</styleSheet>"#);
        let book_rels: Vec<(&str, &str, &str)> = book_rels
            .iter()
            .map(|(id, kind, target)| (id.as_str(), *kind, target.as_str()))
            .collect();
        let root = rels(&[("rId1", "officeDocument", "xl/workbook.xml")]);
        let book_rels = rels(&book_rels);
        let mut all: Vec<(&str, &[u8])> = vec![
            ("_rels/.rels", root.as_bytes()),
            ("xl/workbook.xml", book.as_bytes()),
            ("xl/_rels/workbook.xml.rels", book_rels.as_bytes()),
            ("xl/sharedStrings.xml", sst.as_bytes()),
            ("xl/styles.xml", styles.as_bytes()),
        ];
        all.extend(parts.iter().map(|(n, b)| (n.as_str(), b.as_slice())));
        package(&all)
    }

    /// A `.pptx` whose slides each have a title and these bullet lines, listed in
    /// `presentation.xml` in reverse part order (so show order differs from file names), with
    /// an optional thumbnail.
    pub fn pptx(slides: &[(&str, &[&str])], thumbnail: Option<&[u8]>) -> Vec<u8> {
        const P: &str = "http://schemas.openxmlformats.org/presentationml/2006/main";
        const A: &str = "http://schemas.openxmlformats.org/drawingml/2006/main";
        let count = slides.len();
        let mut pres = format!(
            r#"<?xml version="1.0"?><p:presentation xmlns:p="{P}" xmlns:r="{REL}"><p:sldIdLst>"#
        );
        let mut pres_rels = Vec::new();
        let mut parts: Vec<(String, Vec<u8>)> = Vec::new();
        for (i, (title, lines)) in slides.iter().enumerate() {
            // Slide i is stored as part number count - i.
            let file = count - i;
            let _ = write!(pres, r#"<p:sldId id="{}" r:id="rId{file}"/>"#, 256 + i);
            pres_rels.push((format!("rId{file}"), format!("slides/slide{file}.xml")));
            let mut body = String::new();
            for line in *lines {
                let (level, text) = line.strip_prefix("  ").map_or((0, *line), |rest| (1, rest));
                let _ = write!(
                    body,
                    r#"<a:p><a:pPr lvl="{level}"/><a:r><a:t>{text}</a:t></a:r></a:p>"#
                );
            }
            parts.push((
                format!("ppt/slides/slide{file}.xml"),
                format!(
                    r#"<?xml version="1.0"?><p:sld xmlns:p="{P}" xmlns:a="{A}"><p:cSld><p:spTree><p:sp><p:nvSpPr><p:nvPr><p:ph type="title"/></p:nvPr></p:nvSpPr><p:txBody><a:p><a:r><a:t>{title}</a:t></a:r></a:p></p:txBody></p:sp><p:sp><p:nvSpPr><p:nvPr><p:ph idx="1"/></p:nvPr></p:nvSpPr><p:txBody>{body}</p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#
                )
                .into_bytes(),
            ));
        }
        pres.push_str("</p:sldIdLst></p:presentation>");
        let pres_rels: Vec<(&str, &str, &str)> = pres_rels
            .iter()
            .map(|(id, target)| (id.as_str(), "slide", target.as_str()))
            .collect();
        let pres_rels = rels(&pres_rels);
        let root = format!(
            r#"<?xml version="1.0"?><Relationships xmlns="{PKG_REL}"><Relationship Id="rId1" Type="{REL}/officeDocument" Target="ppt/presentation.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/package/2006/relationships/metadata/thumbnail" Target="docProps/thumbnail.jpeg"/></Relationships>"#
        );
        let mut all: Vec<(&str, &[u8])> = vec![
            ("_rels/.rels", root.as_bytes()),
            ("ppt/presentation.xml", pres.as_bytes()),
            ("ppt/_rels/presentation.xml.rels", pres_rels.as_bytes()),
        ];
        if let Some(thumb) = thumbnail {
            all.push(("docProps/thumbnail.jpeg", thumb));
        }
        all.extend(parts.iter().map(|(n, b)| (n.as_str(), b.as_slice())));
        package(&all)
    }

    /// A 1×1 red PNG, enough for picture decoding and byte round-trip checks.
    pub const PNG_1X1: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f,
        0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8,
        0xcf, 0xc0, 0xf0, 0x1f, 0x00, 0x05, 0x00, 0x01, 0xff, 0x89, 0x99, 0x3d, 0x1d, 0x00, 0x00,
        0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];

    /// An `.xlsx` with full `<worksheet>` inner XML for each sheet, optional hidden sheet names
    /// and extra package parts (drawings, media, relationships).
    pub fn xlsx_rich(
        sheets: &[(&str, &str)],
        hidden: &[&str],
        shared: &[&str],
        styles: &str,
        extra: &[(&str, &[u8])],
    ) -> Vec<u8> {
        const S: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
        let mut book = format!(
            r#"<?xml version="1.0"?><workbook xmlns="{S}" xmlns:r="{REL}"><workbookPr/><sheets>"#
        );
        let mut book_rels = vec![
            ("rIdS".to_owned(), "styles", "styles.xml".to_owned()),
            (
                "rIdT".to_owned(),
                "sharedStrings",
                "sharedStrings.xml".to_owned(),
            ),
        ];
        let mut parts: Vec<(String, Vec<u8>)> = Vec::new();
        for (i, (name, inner)) in sheets.iter().enumerate() {
            let n = i + 1;
            let state = if hidden.contains(name) {
                r#" state="hidden""#
            } else {
                ""
            };
            let _ = write!(
                book,
                r#"<sheet name="{name}" sheetId="{n}"{state} r:id="rId{n}"/>"#
            );
            book_rels.push((
                format!("rId{n}"),
                "worksheet",
                format!("worksheets/sheet{n}.xml"),
            ));
            parts.push((
                format!("xl/worksheets/sheet{n}.xml"),
                format!(
                    r#"<?xml version="1.0"?><worksheet xmlns="{S}" xmlns:r="{REL}">{inner}</worksheet>"#
                )
                .into_bytes(),
            ));
        }
        book.push_str("</sheets></workbook>");
        let mut sst = format!(r#"<?xml version="1.0"?><sst xmlns="{S}">"#);
        for s in shared {
            let _ = write!(sst, "<si><t>{s}</t></si>");
        }
        sst.push_str("</sst>");
        let styles =
            format!(r#"<?xml version="1.0"?><styleSheet xmlns="{S}">{styles}</styleSheet>"#);
        let book_rels: Vec<(&str, &str, &str)> = book_rels
            .iter()
            .map(|(id, kind, target)| (id.as_str(), *kind, target.as_str()))
            .collect();
        let root = rels(&[("rId1", "officeDocument", "xl/workbook.xml")]);
        let book_rels = rels(&book_rels);
        let mut all: Vec<(&str, &[u8])> = vec![
            ("_rels/.rels", root.as_bytes()),
            ("xl/workbook.xml", book.as_bytes()),
            ("xl/_rels/workbook.xml.rels", book_rels.as_bytes()),
            ("xl/sharedStrings.xml", sst.as_bytes()),
            ("xl/styles.xml", styles.as_bytes()),
        ];
        all.extend(parts.iter().map(|(n, b)| (n.as_str(), b.as_slice())));
        all.extend_from_slice(extra);
        package(&all)
    }

    /// A `.docx` whose single paragraph has text and one inline PNG drawing.
    pub fn docx_with_image(body_text: &str, image: &[u8]) -> Vec<u8> {
        let doc = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="{W}" xmlns:r="{REL}"><w:body><w:p><w:r><w:t>{body_text}</w:t></w:r><w:r><w:drawing><wp:inline xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"><a:graphic xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><a:graphicData><pic:pic xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture"><pic:blipFill><a:blip r:embed="rId2"/></pic:blipFill></pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p><w:sectPr/></w:body></w:document>"#
        );
        let styles = format!(r#"<?xml version="1.0"?><w:styles xmlns:w="{W}"></w:styles>"#);
        package(&[
            (
                "_rels/.rels",
                rels(&[("rId1", "officeDocument", "word/document.xml")]).as_bytes(),
            ),
            (
                "word/_rels/document.xml.rels",
                rels(&[
                    ("rId1", "styles", "styles.xml"),
                    ("rId2", "image", "media/image1.png"),
                ])
                .as_bytes(),
            ),
            ("word/document.xml", doc.as_bytes()),
            ("word/styles.xml", styles.as_bytes()),
            ("word/media/image1.png", image),
        ])
    }

    /// A `.pptx` with one slide whose title is followed by these bullet lines and one picture.
    pub fn pptx_with_picture(title: &str, lines: &[&str], image: &[u8]) -> Vec<u8> {
        const P: &str = "http://schemas.openxmlformats.org/presentationml/2006/main";
        const A: &str = "http://schemas.openxmlformats.org/drawingml/2006/main";
        let mut body = String::new();
        for line in lines {
            let _ = write!(body, r#"<a:p><a:r><a:t>{line}</a:t></a:r></a:p>"#);
        }
        let pres = format!(
            r#"<?xml version="1.0"?><p:presentation xmlns:p="{P}" xmlns:r="{REL}"><p:sldIdLst><p:sldId id="256" r:id="rId1"/></p:sldIdLst></p:presentation>"#
        );
        let pres_rels = rels(&[("rId1", "slide", "slides/slide1.xml")]);
        let slide = format!(
            r#"<?xml version="1.0"?><p:sld xmlns:p="{P}" xmlns:a="{A}" xmlns:r="{REL}"><p:cSld><p:spTree><p:sp><p:nvSpPr><p:nvPr><p:ph type="title"/></p:nvPr></p:nvSpPr><p:txBody><a:p><a:r><a:t>{title}</a:t></a:r></a:p></p:txBody></p:sp><p:sp><p:nvSpPr><p:nvPr><p:ph idx="1"/></p:nvPr></p:nvSpPr><p:txBody>{body}</p:txBody></p:sp><p:pic><p:blipFill><a:blip r:embed="rId2"/></p:blipFill></p:pic></p:spTree></p:cSld></p:sld>"#
        );
        let slide_rels = rels(&[("rId2", "image", "../media/image1.png")]);
        let root = rels(&[("rId1", "officeDocument", "ppt/presentation.xml")]);
        package(&[
            ("_rels/.rels", root.as_bytes()),
            ("ppt/presentation.xml", pres.as_bytes()),
            ("ppt/_rels/presentation.xml.rels", pres_rels.as_bytes()),
            ("ppt/slides/slide1.xml", slide.as_bytes()),
            ("ppt/slides/_rels/slide1.xml.rels", slide_rels.as_bytes()),
            ("ppt/media/image1.png", image),
        ])
    }

    /// A minimal `.ods` workbook: one visible sheet with a string and numbers, and a hidden
    /// sheet that must not be listed.
    pub fn ods() -> Vec<u8> {
        let content = r#"<?xml version="1.0" encoding="UTF-8"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" xmlns:style="urn:oasis:names:tc:opendocument:xmlns:style:1.0" office:version="1.2"><office:automatic-styles><style:style style:name="ta1" style:family="table"><style:table-properties table:display="false"/></style:style></office:automatic-styles><office:body><office:spreadsheet><table:table table:name="Visible"><table:table-column table:number-columns-repeated="2"/><table:table-row><table:table-cell office:value-type="string"><text:p>Hello</text:p></table:table-cell><table:table-cell office:value-type="float" office:value="42"><text:p>42</text:p></table:table-cell></table:table-row><table:table-row><table:table-cell office:value-type="float" office:value="3.5"><text:p>3.5</text:p></table:table-cell></table:table-row></table:table><table:table table:name="Hidden" table:style-name="ta1"><table:table-row><table:table-cell office:value-type="string"><text:p>Secret</text:p></table:table-cell></table:table-row></table:table><table:table table:name="Second"><table:table-row><table:table-cell office:value-type="string"><text:p>Next</text:p></table:table-cell></table:table-row></table:table></office:spreadsheet></office:body></office:document-content>"#;
        let manifest = r#"<?xml version="1.0" encoding="UTF-8"?>
<manifest:manifest xmlns:manifest="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0" manifest:version="1.2">
 <manifest:file-entry manifest:full-path="/" manifest:media-type="application/vnd.oasis.opendocument.spreadsheet"/>
 <manifest:file-entry manifest:full-path="content.xml" manifest:media-type="text/xml"/>
</manifest:manifest>"#;
        package(&[
            (
                "mimetype",
                b"application/vnd.oasis.opendocument.spreadsheet",
            ),
            ("META-INF/manifest.xml", manifest.as_bytes()),
            ("content.xml", content.as_bytes()),
        ])
    }

    /// A minimal BIFF8 `.xls` in an OLE compound file: one sheet with `"Hello"` and `42`.
    pub fn xls() -> Vec<u8> {
        fn record(out: &mut Vec<u8>, typ: u16, data: &[u8]) {
            out.extend_from_slice(&typ.to_le_bytes());
            out.extend_from_slice(&(data.len() as u16).to_le_bytes());
            out.extend_from_slice(data);
        }
        let mut bof = Vec::with_capacity(16);
        bof.extend_from_slice(&0x0600_u16.to_le_bytes()); // BIFF8
        bof.extend_from_slice(&0x0005_u16.to_le_bytes()); // workbook globals
        bof.extend_from_slice(&[0; 12]);

        let mut wb = Vec::new();
        record(&mut wb, 0x0809, &bof);
        let bound_at = wb.len();
        let mut bound = Vec::new();
        bound.extend_from_slice(&0_u32.to_le_bytes()); // sheet offset, patched below
        bound.push(0); // visible
        bound.push(0); // worksheet
        bound.push(6);
        bound.push(0); // compressed name
        bound.extend_from_slice(b"Sheet1");
        record(&mut wb, 0x0085, &bound);
        record(&mut wb, 0x000A, &[]);
        let sheet_pos = wb.len() as u32;
        wb[bound_at + 4..bound_at + 8].copy_from_slice(&sheet_pos.to_le_bytes());

        let mut sheet_bof = bof.clone();
        sheet_bof[2..4].copy_from_slice(&0x0010_u16.to_le_bytes()); // worksheet
        record(&mut wb, 0x0809, &sheet_bof);
        let mut label = Vec::new();
        label.extend_from_slice(&0_u16.to_le_bytes()); // row 0
        label.extend_from_slice(&0_u16.to_le_bytes()); // col 0
        label.extend_from_slice(&0_u16.to_le_bytes()); // xf
        label.extend_from_slice(&5_u16.to_le_bytes()); // cch
        label.push(0); // compressed UTF-16 (ASCII)
        label.extend_from_slice(b"Hello");
        record(&mut wb, 0x0204, &label);
        let mut number = Vec::new();
        number.extend_from_slice(&0_u16.to_le_bytes()); // row 0
        number.extend_from_slice(&1_u16.to_le_bytes()); // col 1
        number.extend_from_slice(&0_u16.to_le_bytes()); // xf
        number.extend_from_slice(&42.0_f64.to_le_bytes());
        record(&mut wb, 0x0203, &number);
        record(&mut wb, 0x000A, &[]);
        // A CFB stream below 4096 bytes would live in the mini stream; pad to the cutoff.
        wb.resize(4096, 0);

        let mut file = vec![0u8; 512];
        file[..8].copy_from_slice(&super::OLE_MAGIC);
        file[0x18..0x1A].copy_from_slice(&0x003E_u16.to_le_bytes()); // minor version
        file[0x1A..0x1C].copy_from_slice(&3_u16.to_le_bytes()); // major version
        file[0x1C..0x1E].copy_from_slice(&0xFFFE_u16.to_le_bytes()); // little endian
        file[0x1E..0x20].copy_from_slice(&9_u16.to_le_bytes()); // 512-byte sectors
        file[0x20..0x22].copy_from_slice(&6_u16.to_le_bytes()); // 64-byte minisectors
        file[0x2C..0x30].copy_from_slice(&1_u32.to_le_bytes()); // one FAT sector
        file[0x30..0x34].copy_from_slice(&1_u32.to_le_bytes()); // directory at sector 1
        file[0x38..0x3C].copy_from_slice(&4096_u32.to_le_bytes());
        file[0x3C..0x40].copy_from_slice(&0xFFFF_FFFE_u32.to_le_bytes()); // no mini FAT
        file[0x44..0x48].copy_from_slice(&0xFFFF_FFFE_u32.to_le_bytes()); // no DIFAT chain
        for i in 0..109 {
            let id = if i == 0 { 0_u32 } else { 0xFFFF_FFFF };
            file[0x4C + i * 4..0x50 + i * 4].copy_from_slice(&id.to_le_bytes());
        }
        // FAT sector: sector 0 is the FAT, sector 1 the directory, sectors 2..=9 the stream.
        let mut fat = vec![0xFFFF_FFFF_u32; 128];
        fat[0] = 0xFFFF_FFFD;
        fat[1] = 0xFFFF_FFFE;
        for sector in 2..9 {
            fat[sector] = (sector + 1) as u32;
        }
        fat[9] = 0xFFFF_FFFE;
        for entry in fat {
            file.extend_from_slice(&entry.to_le_bytes());
        }
        let mut dir = vec![0u8; 512];
        let write_dir = |dir: &mut [u8], index: usize, name: &str, start: u32, size: u32| {
            let off = index * 128;
            let units: Vec<u16> = name.encode_utf16().chain([0]).collect();
            for (i, unit) in units.iter().enumerate() {
                dir[off + i * 2..off + i * 2 + 2].copy_from_slice(&unit.to_le_bytes());
            }
            dir[off + 0x40..off + 0x42]
                .copy_from_slice(&u16::try_from(units.len() * 2).unwrap().to_le_bytes());
            dir[off + 0x42] = if index == 0 { 5 } else { 2 };
            dir[off + 0x43] = 1;
            for at in [0x44, 0x48, 0x4C] {
                dir[off + at..off + at + 4].copy_from_slice(&0xFFFF_FFFF_u32.to_le_bytes());
            }
            dir[off + 0x74..off + 0x78].copy_from_slice(&start.to_le_bytes());
            dir[off + 0x78..off + 0x7C].copy_from_slice(&size.to_le_bytes());
        };
        write_dir(&mut dir, 0, "Root Entry", 0xFFFF_FFFE, 0);
        write_dir(&mut dir, 1, "Workbook", 2, 4096);
        file.extend_from_slice(&dir);
        file.extend_from_slice(&wb);
        file
    }

    /// A minimal `.xlsb` zip: one sheet with `"Hello"` and `42`.
    pub fn xlsb() -> Vec<u8> {
        fn put_type(out: &mut Vec<u8>, typ: u16) {
            if typ < 0x80 {
                out.push(typ as u8);
            } else {
                out.push((typ as u8 & 0x7F) | 0x80);
                out.push((typ >> 7) as u8);
            }
        }
        fn put_len(out: &mut Vec<u8>, mut len: usize) {
            let mut byte = (len & 0x7F) as u8;
            len >>= 7;
            while len > 0 {
                out.push(byte | 0x80);
                byte = (len & 0x7F) as u8;
                len >>= 7;
            }
            out.push(byte);
        }
        fn record(out: &mut Vec<u8>, typ: u16, data: &[u8]) {
            put_type(out, typ);
            put_len(out, data.len());
            out.extend_from_slice(data);
        }
        fn wide(out: &mut Vec<u8>, text: &str) {
            let units: Vec<u16> = text.encode_utf16().collect();
            out.extend_from_slice(&(units.len() as u32).to_le_bytes());
            for unit in units {
                out.extend_from_slice(&unit.to_le_bytes());
            }
        }
        let mut wb = Vec::new();
        let mut bundle = Vec::new();
        bundle.extend_from_slice(&0_u32.to_le_bytes()); // visible
        bundle.extend_from_slice(&1_u32.to_le_bytes()); // tab id
        bundle.extend_from_slice(&4_u32.to_le_bytes()); // rel id length in characters
        for unit in "rId1".encode_utf16() {
            bundle.extend_from_slice(&unit.to_le_bytes());
        }
        wide(&mut bundle, "LegacyB");
        record(&mut wb, 0x009C, &bundle); // BrtBundleSh
        record(&mut wb, 0x0090, &[]); // BrtEndBundleShs
        record(&mut wb, 0x009D, &[]); // BrtEndNames (ends the workbook stream)

        let mut sheet = Vec::new();
        let mut dim = Vec::new();
        for value in [0_u32, 0, 0, 1] {
            dim.extend_from_slice(&value.to_le_bytes());
        }
        record(&mut sheet, 0x0094, &dim); // BrtWsDim: A1:B1
        record(&mut sheet, 0x0091, &[]); // BrtBeginSheetData
        record(&mut sheet, 0x0000, &0_u32.to_le_bytes()); // BrtRowHdr row 0
        let mut text = Vec::new();
        text.extend_from_slice(&0_u32.to_le_bytes()); // col 0
        text.extend_from_slice(&0_u32.to_le_bytes()); // style
        wide(&mut text, "Hello");
        record(&mut sheet, 0x0006, &text); // BrtCellSt
        let mut num = Vec::new();
        num.extend_from_slice(&1_u32.to_le_bytes()); // col 1
        num.extend_from_slice(&0_u32.to_le_bytes()); // style
        num.extend_from_slice(&42.0_f64.to_le_bytes());
        record(&mut sheet, 0x0005, &num); // BrtCellReal
        record(&mut sheet, 0x0092, &[]); // BrtEndSheetData

        let rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.bin"/></Relationships>"#;
        package(&[
            ("xl/workbook.bin", wb.as_slice()),
            ("xl/_rels/workbook.bin.rels", rels.as_bytes()),
            ("xl/worksheets/sheet1.bin", sheet.as_slice()),
        ])
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    fn doc(body: &str) -> Document {
        read_document(Cursor::new(fixtures::docx(body))).unwrap()
    }

    fn text(spans: &[Span]) -> String {
        spans.iter().map(|s| s.text.as_str()).collect()
    }

    fn para(style: &str, runs: &str) -> String {
        format!(r#"<w:p><w:pPr><w:pStyle w:val="{style}"/></w:pPr>{runs}</w:p>"#)
    }

    fn run(text: &str) -> String {
        format!(r#"<w:r><w:t xml:space="preserve">{text}</w:t></w:r>"#)
    }

    #[test]
    fn office_kinds_by_extension() {
        assert_eq!(office_kind("Report.DOCX"), Some(OfficeKind::Document));
        assert_eq!(office_kind("a.xlsm"), Some(OfficeKind::Workbook));
        assert_eq!(office_kind("deck.ppsx"), Some(OfficeKind::Presentation));
        // Only `.doc`/`.ppt` stay unsupported; `.xls`/`.xlsb`/`.ods` are previewed as legacy workbooks.
        assert_eq!(office_kind("old.doc"), None);
        assert_eq!(office_kind("old.xls"), Some(OfficeKind::LegacyWorkbook));
        assert_eq!(office_kind("old.xlsb"), Some(OfficeKind::LegacyWorkbook));
        assert_eq!(office_kind("old.ods"), Some(OfficeKind::LegacyWorkbook));
        assert_eq!(office_kind("old.ppt"), None);
        assert_eq!(office_kind("docx"), None);
    }

    #[test]
    fn document_headings_runs_and_lists() {
        let body = [
            para("h1", &run("Title")),
            para("h2", &run("Sub")),
            r#"<w:p><w:r><w:t>plain </w:t></w:r><w:r><w:rPr><w:b/></w:rPr><w:t>bold</w:t></w:r><w:r><w:rPr><w:i/><w:b w:val="0"/></w:rPr><w:t> it&amp;al</w:t></w:r></w:p>"#.to_owned(),
            r#"<w:p><w:pPr><w:numPr><w:ilvl w:val="1"/><w:numId w:val="7"/></w:numPr></w:pPr><w:r><w:t>nested</w:t></w:r></w:p>"#.to_owned(),
            para("ListBullet", &run("styled bullet")),
            r#"<w:p><w:pPr><w:outlineLvl w:val="2"/></w:pPr><w:r><w:t>outline</w:t></w:r></w:p>"#.to_owned(),
            para("Heading3", &run("by id")),
        ]
        .concat();
        let doc = doc(&body);
        assert!(!doc.truncated);
        let b = &doc.blocks;
        assert!(matches!(&b[0], Block::Heading { level: 1, spans } if text(spans) == "Title"));
        assert!(matches!(&b[1], Block::Heading { level: 2, .. }));
        let Block::Paragraph(spans) = &b[2] else {
            panic!("paragraph expected, got {:?}", b[2]);
        };
        assert_eq!(
            spans,
            &[
                Span {
                    text: "plain ".into(),
                    bold: false,
                    italic: false
                },
                Span {
                    text: "bold".into(),
                    bold: true,
                    italic: false
                },
                Span {
                    text: " it&al".into(),
                    bold: false,
                    italic: true
                },
            ]
        );
        assert!(matches!(&b[3], Block::ListItem { depth: 1, spans } if text(spans) == "nested"));
        assert!(matches!(&b[4], Block::ListItem { depth: 0, .. }));
        assert!(matches!(&b[5], Block::Heading { level: 3, .. }));
        // Without a style entry, the built-in id still reads as a heading.
        assert!(matches!(&b[6], Block::Heading { level: 3, .. }));
    }

    #[test]
    fn document_text_resolves_references_cdata_and_cjk() {
        let p = |runs: &str| format!("<w:p>{runs}</w:p>");
        let body = [
            p(&run(
                "a &lt;b&gt; &quot;c&quot; &apos;d&apos; &#x41;&#66; &#x4E2D;&#25991;",
            )),
            p(&run("中文 テキスト 한국어")),
            p("<w:r><w:t><![CDATA[x < y & z]]></w:t></w:r>"),
            // DTD entities are never expanded: an unknown one is dropped.
            p(&run("before &custom; after")),
        ]
        .concat();
        let doc = doc(&body);
        let texts: Vec<String> = doc
            .blocks
            .iter()
            .map(|b| match b {
                Block::Paragraph(spans) => text(spans),
                other => panic!("paragraph expected, got {other:?}"),
            })
            .collect();
        assert_eq!(
            texts,
            [
                "a <b> \"c\" 'd' AB 中文",
                "中文 テキスト 한국어",
                "x < y & z",
                "before  after",
            ]
        );
    }

    #[test]
    fn invalid_utf8_in_a_complete_part_is_malformed() {
        let mut xml = b"<w:document><w:body><w:p><w:r><w:t>bad ".to_vec();
        xml.extend_from_slice(&[0xFF, 0xFE]);
        xml.extend_from_slice(b"</w:t></w:r></w:p></w:body></w:document>");
        let part = Part {
            bytes: xml,
            truncated: false,
        };
        assert!(matches!(
            parse_document(&part, &HashMap::new(), &HashMap::new()),
            Err(OfficeError::Malformed)
        ));
    }

    #[test]
    fn a_cap_inside_a_multibyte_character_ends_the_part() {
        let xml = "<w:document><w:body><w:p><w:r><w:t>first</w:t></w:r></w:p><w:p><w:r><w:t>中文";
        // Cut after the first byte of the last character.
        let cut = xml.len() - "文".len() + 1;
        let part = Part {
            bytes: xml.as_bytes()[..cut].to_vec(),
            truncated: true,
        };
        let doc = parse_document(&part, &HashMap::new(), &HashMap::new()).unwrap();
        assert_eq!(doc.blocks.len(), 1);
        assert!(matches!(&doc.blocks[0], Block::Paragraph(spans) if text(spans) == "first"));
    }

    #[test]
    fn document_tables_breaks_and_images() {
        let cell = |t: &str| format!("<w:tc><w:p>{}</w:p></w:tc>", run(t));
        let body = [
            format!(
                "<w:tbl><w:tr>{}{}</w:tr><w:tr>{}<w:tc><w:p>{}</w:p><w:p>{}</w:p></w:tc></w:tr></w:tbl>",
                cell("a"),
                cell("b"),
                cell("c"),
                run("d1"),
                run("d2")
            ),
            format!(
                r#"<w:p>{}<w:r><w:br w:type="page"/></w:r>{}</w:p>"#,
                run("before"),
                run("after")
            ),
            // The drawing's text box text is skipped, and the drawing shows as an image.
            r#"<w:p><w:r><w:drawing><wp:inline xmlns:wp="x"><w:txbxContent><w:p><w:r><w:t>hidden</w:t></w:r></w:p></w:txbxContent></wp:inline></w:drawing></w:r></w:p>"#.to_owned(),
            r"<w:p/><w:p/><w:p/>".to_owned(),
            r"<w:p><w:pPr><w:pageBreakBefore/></w:pPr><w:r><w:t>new page</w:t><w:tab/><w:t>x</w:t></w:r></w:p>".to_owned(),
            r"<w:p/>".to_owned(),
        ]
        .concat();
        let doc = doc(&body);
        let b = &doc.blocks;
        assert_eq!(
            b[0],
            Block::Table(vec![
                vec!["a".into(), "b".into()],
                vec!["c".into(), "d1\nd2".into()]
            ])
        );
        assert!(matches!(&b[1], Block::Paragraph(s) if text(s) == "before"));
        assert_eq!(b[2], Block::PageBreak);
        assert!(matches!(&b[3], Block::Paragraph(s) if text(s) == "after"));
        assert_eq!(b[4], Block::Image);
        // Three blank paragraphs collapse to one; trailing blanks go.
        assert_eq!(b[5], Block::Paragraph(Vec::new()));
        assert_eq!(b[6], Block::PageBreak);
        assert!(matches!(&b[7], Block::Paragraph(s) if text(s) == "new page    x"));
        assert_eq!(b.len(), 8);
    }

    #[test]
    fn long_documents_are_truncated() {
        let body = para("Normal", &run("line")).repeat(MAX_BLOCKS + 10);
        let doc = doc(&body);
        assert_eq!(doc.blocks.len(), MAX_BLOCKS);
        assert!(doc.truncated);
    }

    #[test]
    fn broken_and_protected_files_are_reported() {
        // Not a zip
        assert!(matches!(
            read_document(Cursor::new(b"hello world".to_vec())),
            Err(OfficeError::Malformed)
        ));
        // Encrypted OOXML is an OLE compound file.
        let mut ole = OLE_MAGIC.to_vec();
        ole.resize(4096, 0);
        assert!(matches!(
            read_workbook(Cursor::new(ole), 0),
            Err(OfficeError::Protected)
        ));
        // Broken XML in a complete part
        let bad = fixtures::package(&[("word/document.xml", b"<w:document><w:body><w:p></w:x>")]);
        assert!(matches!(
            read_document(Cursor::new(bad)),
            Err(OfficeError::Malformed)
        ));
        // A zip without the main part
        let empty = fixtures::package(&[("other.txt", b"x")]);
        assert!(matches!(
            read_presentation(Cursor::new(empty)),
            Err(OfficeError::Malformed)
        ));
    }

    #[test]
    fn zip_bombs_stop_at_the_cap() {
        // 16 MB of text inside a few dozen KB: reading stops at the cap and the preview says
        // it's truncated.
        let mut huge = br#"<w:document xmlns:w="w"><w:body><w:p><w:r><w:t>start</w:t></w:r></w:p><w:p><w:r><w:t>"#.to_vec();
        huge.resize(16 * 1024 * 1024, b'a');
        let bomb = fixtures::package(&[("word/document.xml", &huge)]);
        assert!(bomb.len() < 1024 * 1024);
        let doc = read_document(Cursor::new(bomb)).unwrap();
        assert!(doc.truncated);
        assert!(matches!(&doc.blocks[0], Block::Paragraph(s) if text(s) == "start"));
    }

    #[test]
    fn workbook_names_and_strings_are_unescaped() {
        let data = r#"<row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1" t="inlineStr"><is><t>&#x4E2D;&amp;文</t></is></c></row>"#;
        let bytes = fixtures::xlsx(&[("R&amp;D &#x4E2D;文", data)], &["売上 &lt;合計&gt;"], "");
        let book = read_workbook(Cursor::new(bytes), 0).unwrap();
        assert_eq!(book.names, ["R&D 中文"]);
        let row: Vec<&str> = book.sheet.rows[0].iter().map(|c| c.text.as_str()).collect();
        assert_eq!(row, ["売上 <合計>", "中&文"]);
    }

    #[test]
    fn workbook_cells_and_formats() {
        let styles = r#"<numFmts><numFmt numFmtId="164" formatCode="yyyy/mm/dd"/><numFmt numFmtId="165" formatCode="0.0%"/><numFmt numFmtId="166" formatCode="&quot;$&quot;#,##0.00"/><numFmt numFmtId="167" formatCode="[h]:mm:ss"/></numFmts><cellStyleXfs><xf numFmtId="14"/></cellStyleXfs><cellXfs><xf numFmtId="0"/><xf numFmtId="164"/><xf numFmtId="165"/><xf numFmtId="166"/><xf numFmtId="9"/><xf numFmtId="14"/><xf numFmtId="22"/><xf numFmtId="167"/></cellXfs>"#;
        let data = r#"<row r="1"><c r="A1" t="s"><v>0</v></c><c r="C1" t="inlineStr"><is><t>inline</t></is></c></row><row r="2"><c r="A2" s="1"><v>45366</v></c><c r="B2" s="2"><v>0.125</v></c><c r="C2" s="3"><v>1234.5</v></c><c r="D2" s="4"><v>0.5</v></c></row><row r="4"><c r="A4" s="5"><v>60</v></c><c r="B4" s="6"><v>45366.5</v></c><c r="C4" s="7"><v>0.75</v></c><c r="D4" t="b"><v>1</v></c><c r="E4" t="e"><v>#DIV/0!</v></c><c r="F4" t="s"><v>1</v></c></row>"#;
        let bytes = fixtures::xlsx(
            &[
                ("First", data),
                ("Second", r#"<row r="1"><c r="B1"><v>7</v></c></row>"#),
            ],
            &["hello", "x&lt;y"],
            styles,
        );
        let book = read_workbook(Cursor::new(bytes.clone()), 0).unwrap();
        assert_eq!(book.names, ["First", "Second"]);
        let rows: Vec<Vec<&str>> = book
            .sheet
            .rows
            .iter()
            .map(|r| r.iter().map(|c| c.text.as_str()).collect())
            .collect();
        assert_eq!(
            rows,
            [
                vec!["hello", "", "inline", "", "", ""],
                vec!["2024-03-15", "12.5%", "$1,234.50", "50%", "", ""],
                vec![""; 6],
                vec![
                    "1900-02-29",
                    "2024-03-15 12:00",
                    "18:00:00",
                    "TRUE",
                    "#DIV/0!",
                    "x<y"
                ],
            ]
        );
        assert!(book.sheet.rows[1][2].numeric);
        assert!(!book.sheet.rows[0][0].numeric);
        assert!(!book.sheet.more_rows && !book.sheet.more_cols);
        let second = read_workbook(Cursor::new(bytes), 1).unwrap();
        assert_eq!(second.index, 1);
        assert_eq!(
            second.sheet.rows,
            [vec![
                Cell::default(),
                Cell {
                    text: "7".into(),
                    numeric: true,
                    style: CellStyle::default(),
                }
            ]]
        );
    }

    #[test]
    fn large_sheets_show_the_top_left() {
        let mut data = String::new();
        for r in 1..=SHEET_ROWS + 5 {
            let _ = write!(
                data,
                r#"<row r="{r}"><c r="A{r}"><v>{r}</v></c><c r="AZ{r}"><v>1</v></c></row>"#
            );
        }
        let book = read_workbook(Cursor::new(fixtures::xlsx(&[("S", &data)], &[], "")), 0).unwrap();
        assert_eq!(book.sheet.rows.len(), SHEET_ROWS as usize);
        assert_eq!(book.sheet.columns(), 1);
        assert!(book.sheet.more_rows);
        assert!(book.sheet.more_cols);
    }

    #[test]
    fn column_names_and_refs() {
        assert_eq!(column_name(0), "A");
        assert_eq!(column_name(25), "Z");
        assert_eq!(column_name(26), "AA");
        assert_eq!(column_name(701), "ZZ");
        assert_eq!(column_name(702), "AAA");
        assert_eq!(parse_ref("AB12"), (Some(28), Some(12)));
        assert_eq!(parse_ref("$C$3"), (Some(3), Some(3)));
        assert_eq!(parse_ref("7"), (None, Some(7)));
    }

    #[test]
    fn format_codes_are_classified() {
        let date = |time, seconds| Format::Date {
            date: true,
            time,
            seconds,
        };
        assert_eq!(classify_format("yyyy-mm-dd"), date(false, false));
        assert_eq!(classify_format("[$-404]e/m/d"), date(false, false));
        assert_eq!(classify_format("m/d/yy h:mm"), date(true, false));
        assert_eq!(classify_format("mmm"), date(false, false));
        assert_eq!(classify_format("0.00%"), Format::Percent(2));
        assert_eq!(classify_format("[Red]0%;-0%"), Format::Percent(0));
        assert_eq!(classify_format("0.00E+00"), Format::General);
        assert_eq!(
            classify_format("\"days\" 0"),
            Format::Number(NumberFormat {
                decimals: 0,
                thousands: false,
                prefix: "days ".into(),
                suffix: String::new(),
                parentheses_negative: false,
            })
        );
        assert_eq!(
            classify_format("#,##0.00_);[Red](#,##0.00)"),
            Format::Number(NumberFormat {
                decimals: 2,
                thousands: true,
                prefix: String::new(),
                suffix: String::new(),
                parentheses_negative: true,
            })
        );
        assert_eq!(classify_format("General"), Format::General);
        assert_eq!(
            classify_format("mm:ss"),
            Format::Date {
                date: false,
                time: true,
                seconds: true
            }
        );
        // 1904 date system and out-of-range serials
        assert_eq!(
            format_date(0.0, true, (true, false, false)).as_deref(),
            Some("1904-01-01")
        );
        assert_eq!(
            format_date(1.0, false, (true, false, false)).as_deref(),
            Some("1900-01-01")
        );
        assert_eq!(
            format_date(61.0, false, (true, false, false)).as_deref(),
            Some("1900-03-01")
        );
        assert_eq!(format_date(-1.0, false, (true, false, false)), None);
        assert_eq!(format_number("abc", &Format::Percent(1), false), "abc");
    }

    #[test]
    fn presentation_slides_in_show_order() {
        let thumb = [0xFF_u8, 0xD8, 0xFF, 0xE0];
        let bytes = fixtures::pptx(
            &[
                ("Intro", &["Point one", "  sub point"]),
                ("Second", &[]),
                ("Third &amp; last", &["Done"]),
            ],
            Some(&thumb),
        );
        let deck = read_presentation(Cursor::new(bytes)).unwrap();
        assert_eq!(deck.count, 3);
        assert!(!deck.truncated);
        assert_eq!(deck.thumbnail.as_deref(), Some(&thumb[..]));
        let titles: Vec<&str> = deck.slides.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(titles, ["Intro", "Second", "Third & last"]);
        assert_eq!(
            deck.slides[0].lines,
            [(0, "Point one".to_owned()), (1, "sub point".to_owned())]
        );
        assert!(deck.slides[1].lines.is_empty());
        let none = read_presentation(Cursor::new(fixtures::pptx(&[("A", &[])], None))).unwrap();
        assert_eq!(none.thumbnail, None);
    }

    #[test]
    fn relationship_targets_resolve() {
        assert_eq!(resolve("ppt", "slides/slide1.xml"), "ppt/slides/slide1.xml");
        assert_eq!(
            resolve("xl/worksheets", "../sharedStrings.xml"),
            "xl/sharedStrings.xml"
        );
        assert_eq!(resolve("word", "/word/styles.xml"), "word/styles.xml");
        assert_eq!(resolve("", "xl/workbook.xml"), "xl/workbook.xml");
    }

    #[test]
    fn oversized_files_are_refused() {
        struct Huge(u64);
        impl Read for Huge {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Ok(0)
            }
        }
        impl Seek for Huge {
            fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
                Ok(match pos {
                    SeekFrom::End(_) => self.0,
                    _ => 0,
                })
            }
        }
        assert!(matches!(
            read_document(Huge(MAX_FILE + 1)),
            Err(OfficeError::TooLarge)
        ));
    }
    /// Every line a text search sees, in order.
    fn search_lines(bytes: Vec<u8>, kind: OfficeKind) -> Vec<String> {
        let mut lines = Vec::new();
        let hit: Option<()> = search_text(Cursor::new(bytes), kind, &mut || false, &mut |line| {
            lines.push(line.to_owned());
            None
        })
        .unwrap();
        assert!(hit.is_none());
        lines
    }

    #[test]
    fn search_reads_document_paragraphs_tables_and_text_boxes() {
        let body = format!(
            "{}{}<w:tbl><w:tr><w:tc>{}</w:tc><w:tc>{}</w:tc></w:tr></w:tbl>{}",
            para(
                "h1",
                "<w:r><w:t>Invoice </w:t></w:r><w:r><w:t>No. 7</w:t></w:r>"
            ),
            para(
                "",
                "<w:r><w:t>before</w:t><w:tab/><w:t>tab</w:t></w:r><w:r><mc:AlternateContent><mc:Choice><w:drawing><w:txbxContent><w:p><w:r><w:t>in a box</w:t></w:r></w:p></w:txbxContent></w:drawing></mc:Choice><mc:Fallback><w:pict><w:p><w:r><w:t>in a box</w:t></w:r></w:p></w:pict></mc:Fallback></mc:AlternateContent></w:r><w:r><w:t>after</w:t></w:r>",
            ),
            para("", &run("cell &amp; one")),
            para("", &run("總金額 1,200")),
            para(
                "",
                "<w:r><w:delText>deleted</w:delText><w:instrText>PAGE</w:instrText><w:t>kept</w:t></w:r>"
            ),
        );
        assert_eq!(
            search_lines(fixtures::docx(&body), OfficeKind::Document),
            [
                "Invoice No. 7",
                "before tab",
                "in a box",
                "after",
                "cell & one",
                "總金額 1,200",
                "kept"
            ],
            "the fallback copy, deleted text and field codes are skipped"
        );
    }

    #[test]
    fn search_reads_shared_strings_and_every_sheets_values() {
        let book = fixtures::xlsx(
            &[
                (
                    "One",
                    r#"<row r="1"><c r="A1" t="s"><v>1</v></c><c r="B1"><f>SUM(C1)</f><v>3.5</v></c></row>"#,
                ),
                (
                    "Two",
                    r#"<row r="900"><c r="ZZ900" t="inlineStr"><is><t>far away</t></is></c><c r="A1" t="str"><v>formula text</v></c></row>"#,
                ),
            ],
            &["first", "second<rPh><t>ruby</t></rPh>"],
            "",
        );
        assert_eq!(
            search_lines(book, OfficeKind::Workbook),
            ["first", "second", "3.5", "far away", "formula text"],
            "shared-string indices and formulas aren't text; sheets aren't cut at the preview size"
        );
    }

    #[test]
    fn search_reads_slides_in_show_order() {
        let deck = fixtures::pptx(&[("Intro", &["hello"]), ("Second", &["world"])], None);
        assert_eq!(
            search_lines(deck, OfficeKind::Presentation),
            ["Intro", "hello", "Second", "world"]
        );
    }

    #[test]
    fn search_stops_on_a_hit_on_stop_and_at_the_budget() {
        let deck = fixtures::pptx(&[("Intro", &["hello"]), ("Second", &["world"])], None);
        let mut seen = 0;
        let hit = search_text(
            Cursor::new(deck.clone()),
            OfficeKind::Presentation,
            &mut || false,
            &mut |line| {
                seen += 1;
                (line == "hello").then_some(line.len())
            },
        )
        .unwrap();
        assert_eq!((hit, seen), (Some(5), 2));
        let stopped: Option<()> = search_text(
            Cursor::new(deck),
            OfficeKind::Presentation,
            &mut || true,
            &mut |_| Some(()),
        )
        .unwrap();
        assert_eq!(stopped, None);
        // A zip bomb: 80 MB of one paragraph inside a small file ends at the part cap.
        let mut huge = br#"<w:document xmlns:w="w"><w:body><w:p><w:r><w:t>"#.to_vec();
        huge.resize(80 * 1024 * 1024, b'a');
        huge.extend_from_slice(b"needle</w:t></w:r></w:p></w:body></w:document>");
        let bomb = fixtures::package(&[("word/document.xml", &huge)]);
        let hit = search_text(
            Cursor::new(bomb),
            OfficeKind::Document,
            &mut || false,
            &mut |line| line.contains("needle").then_some(()),
        )
        .unwrap();
        assert_eq!(hit, None, "the end is past the cap");
        // Encrypted packages and broken files are errors.
        let mut ole = OLE_MAGIC.to_vec();
        ole.resize(4096, 0);
        assert!(matches!(
            search_text::<()>(
                Cursor::new(ole),
                OfficeKind::Document,
                &mut || false,
                &mut |_| None
            ),
            Err(OfficeError::Protected)
        ));
    }

    #[test]
    fn worksheet_reads_styles_merges_sizes_and_hidden_rows_cols() {
        let styles = r##"<numFmts count="1"><numFmt numFmtId="164" formatCode="#,##0.00"/></numFmts>
<fonts count="2">
 <font><sz val="11"/><color theme="1"/><name val="Calibri"/></font>
 <font><b/><i/><u/><sz val="14"/><color rgb="FFFF0000"/><name val="Arial"/></font>
</fonts>
<fills count="3">
 <fill><patternFill patternType="none"/></fill>
 <fill><patternFill patternType="gray125"/></fill>
 <fill><patternFill patternType="solid"><fgColor rgb="FFFFFF00"/><bgColor indexed="64"/></patternFill></fill>
</fills>
<borders count="2">
 <border><left/><right/><top/><bottom/><diagonal/></border>
 <border><left style="thin"><color rgb="FF00FF00"/></left><right style="medium"><color rgb="FF0000FF"/></right><top/><bottom/><diagonal/></border>
</borders>
<cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs>
<cellXfs count="3">
 <xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/>
 <xf numFmtId="164" fontId="1" fillId="2" borderId="1" xfId="0" applyNumberFormat="1" applyFont="1" applyFill="1" applyBorder="1" applyAlignment="1"><alignment horizontal="center"/></xf>
 <xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0" applyAlignment="1"><alignment horizontal="right"/></xf>
</cellXfs>"##;
        let data = r#"<cols>
 <col min="1" max="1" width="18" customWidth="1"/>
 <col min="2" max="2" width="4" hidden="1"/>
</cols>
<sheetData>
 <row r="1" ht="30" customHeight="1"><c r="A1" s="1"><v>1234.5</v></c></row>
 <row r="2" hidden="1"><c r="A2" t="inlineStr"><is><t>HiddenRow</t></is></c></row>
 <row r="3"><c r="B3" t="inlineStr"><is><t>HiddenCol</t></is></c><c r="C3" s="2" t="inlineStr"><is><t>Right</t></is></c></row>
 <row r="4"><c r="A4" t="inlineStr"><is><t>Merged</t></is></c></row>
</sheetData>
<mergeCells count="1"><mergeCell ref="A4:C5"/></mergeCells>"#;
        let other = r#"<sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>Second</t></is></c></row></sheetData>"#;
        let bytes = fixtures::xlsx_rich(
            &[("Data", data), ("Secret", other), ("Second", other)],
            &["Secret"],
            &[],
            styles,
            &[],
        );
        let book = read_workbook(Cursor::new(bytes.clone()), 0).unwrap();
        assert_eq!(book.names, vec!["Data", "Second"]);
        let sheet = &book.sheet;
        assert_eq!((sheet.rows.len(), sheet.columns()), (5, 3));

        let a1 = &sheet.rows[0][0];
        assert_eq!(a1.text, "1,234.50");
        assert!(a1.numeric);
        assert!(a1.style.bold && a1.style.italic && a1.style.underline);
        assert_eq!(a1.style.color, Some(0xFF0000));
        assert_eq!(a1.style.font_size, 14.0);
        assert_eq!(a1.style.fill, Some(0xFFFF00));
        assert_eq!(a1.style.align, HAlign::Center);
        assert_eq!(
            a1.style.borders.left,
            Some(Border {
                color: Some(0x00FF00),
                width: 1
            })
        );
        assert_eq!(
            a1.style.borders.right,
            Some(Border {
                color: Some(0x0000FF),
                width: 2
            })
        );
        assert!(a1.style.borders.top.is_none() && a1.style.borders.bottom.is_none());

        let c3 = &sheet.rows[2][2];
        assert_eq!(c3.text, "Right");
        assert_eq!(c3.style.align, HAlign::Right);
        assert!(!c3.style.bold);

        assert_eq!(sheet.row(0).height, 30.0);
        assert!(!sheet.row(0).hidden);
        assert!(sheet.row(1).hidden);
        assert_eq!(sheet.row(2).height, 15.0);
        assert_eq!(sheet.col_info[0].width, Some(18.0));
        assert!(sheet.col_info[1].hidden);
        assert_eq!(sheet.column(2).width, None);

        assert_eq!(
            sheet.merges,
            vec![Merge {
                row: 3,
                col: 0,
                rows: 2,
                cols: 3
            }]
        );

        // Switching sheets (0-based after hidden ones are dropped).
        let second = read_workbook(Cursor::new(bytes), 1).unwrap();
        assert_eq!(second.index, 1);
        assert_eq!(second.sheet.rows[0][0].text, "Second");
    }

    #[test]
    fn theme_and_indexed_colours_resolve() {
        assert_eq!(
            resolve_color(
                Some(RawColor::Theme(4, 0.0)),
                &DEFAULT_THEME,
                &DEFAULT_INDEXED
            ),
            Some(0x4472C4)
        );
        assert_eq!(
            resolve_color(Some(RawColor::Indexed(5)), &DEFAULT_THEME, &DEFAULT_INDEXED),
            Some(0xFFFF00)
        );
        // A positive tint lightens a dark theme colour; a custom indexed palette wins.
        let lightened = resolve_color(
            Some(RawColor::Theme(1, 0.5)),
            &DEFAULT_THEME,
            &DEFAULT_INDEXED,
        )
        .expect("theme colour");
        assert_eq!(lightened, 0x808080);
        let custom = [0x123456_u32];
        assert_eq!(
            resolve_color(Some(RawColor::Indexed(0)), &DEFAULT_THEME, &custom),
            Some(0x123456)
        );
    }

    #[test]
    fn worksheet_reads_drawing_anchors_and_pictures() {
        const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
        let drawing = format!(
            r#"<?xml version="1.0"?><xdr:wsDr xmlns:xdr="http://schemas.openxmlformats.org/drawingml/2006/spreadsheetDrawing" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="{REL}">
<xdr:twoCellAnchor>
 <xdr:from><xdr:col>0</xdr:col><xdr:colOff>0</xdr:colOff><xdr:row>0</xdr:row><xdr:rowOff>0</xdr:rowOff></xdr:from>
 <xdr:to><xdr:col>2</xdr:col><xdr:colOff>0</xdr:colOff><xdr:row>3</xdr:row><xdr:rowOff>0</xdr:rowOff></xdr:to>
 <xdr:pic><xdr:blipFill><a:blip r:embed="rId1"/></xdr:blipFill></xdr:pic>
 <xdr:clientData/>
</xdr:twoCellAnchor>
<xdr:oneCellAnchor>
 <xdr:from><xdr:col>2</xdr:col><xdr:colOff>9525</xdr:colOff><xdr:row>1</xdr:row><xdr:rowOff>0</xdr:rowOff></xdr:from>
 <xdr:ext cx="952500" cy="476250"/>
 <xdr:pic><xdr:blipFill><a:blip r:embed="rId2"/></xdr:blipFill></xdr:pic>
 <xdr:clientData/>
</xdr:oneCellAnchor>
<xdr:absoluteAnchor>
 <xdr:pos x="190500" y="285750"/>
 <xdr:ext cx="190500" cy="95250"/>
 <xdr:pic><xdr:blipFill><a:blip r:embed="rId3"/></xdr:blipFill></xdr:pic>
 <xdr:clientData/>
</xdr:absoluteAnchor>
<xdr:twoCellAnchor>
 <xdr:from><xdr:col>0</xdr:col><xdr:colOff>0</xdr:colOff><xdr:row>5</xdr:row><xdr:rowOff>0</xdr:rowOff></xdr:from>
 <xdr:to><xdr:col>2</xdr:col><xdr:colOff>0</xdr:colOff><xdr:row>6</xdr:row><xdr:rowOff>0</xdr:rowOff></xdr:to>
 <xdr:graphicFrame><a:graphic><a:graphicData><a:blip r:embed="rId1"/></a:graphicData></a:graphic></xdr:graphicFrame>
 <xdr:clientData/>
</xdr:twoCellAnchor>
</xdr:wsDr>"#
        );
        let sheet = r#"<sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>Pic</t></is></c></row></sheetData><drawing r:id="rId1"/>"#;
        let sheet_rels = fixtures::rels(&[("rId1", "drawing", "../drawings/drawing1.xml")]);
        let drawing_rels = fixtures::rels(&[
            ("rId1", "image", "../media/image1.png"),
            ("rId2", "image", "../media/image2.emf"),
            ("rId3", "image", "../media/image3.png"),
        ]);
        let bytes = fixtures::xlsx_rich(
            &[("Pics", sheet)],
            &[],
            &[],
            "",
            &[
                ("xl/worksheets/_rels/sheet1.xml.rels", sheet_rels.as_bytes()),
                ("xl/drawings/drawing1.xml", drawing.as_bytes()),
                (
                    "xl/drawings/_rels/drawing1.xml.rels",
                    drawing_rels.as_bytes(),
                ),
                ("xl/media/image1.png", fixtures::PNG_1X1),
                ("xl/media/image2.emf", b"emf"),
                ("xl/media/image3.png", fixtures::PNG_1X1),
            ],
        );
        let book = read_workbook(Cursor::new(bytes), 0).unwrap();
        let images = &book.sheet.images;
        assert_eq!(images.len(), 3, "a chart frame is not a picture");
        assert_eq!(
            images[0].anchor,
            Anchor::TwoCell {
                from_row: 0,
                from_col: 0,
                from_row_off: 0,
                from_col_off: 0,
                to_row: 3,
                to_col: 2,
                to_row_off: 0,
                to_col_off: 0,
            }
        );
        assert_eq!(images[0].picture.format, PictureFormat::Png);
        assert_eq!(&*images[0].picture.data, fixtures::PNG_1X1);
        assert_eq!(
            images[1].anchor,
            Anchor::OneCell {
                row: 1,
                col: 2,
                row_off: 0,
                col_off: 9525,
                width: 952500,
                height: 476250,
            }
        );
        assert_eq!(images[1].picture.format, PictureFormat::Emf);
        assert_eq!(
            images[2].anchor,
            Anchor::Absolute {
                x: 190500,
                y: 285750,
                width: 190500,
                height: 95250,
            }
        );
        assert_eq!(images[2].picture.format, PictureFormat::Png);
    }

    #[test]
    fn legacy_xls_and_xlsb_read_values() {
        let xls = read_legacy_workbook(Cursor::new(fixtures::xls()), 0).unwrap();
        assert_eq!(xls.names, vec!["Sheet1"]);
        assert_eq!(xls.sheet.rows.len(), 1);
        assert_eq!(xls.sheet.rows[0][0].text, "Hello");
        assert!(!xls.sheet.rows[0][0].numeric);
        assert_eq!(xls.sheet.rows[0][1].text, "42");
        assert!(xls.sheet.rows[0][1].numeric);

        let xlsb = read_legacy_workbook(Cursor::new(fixtures::xlsb()), 0).unwrap();
        assert_eq!(xlsb.names, vec!["LegacyB"]);
        assert_eq!(xlsb.sheet.rows.len(), 1);
        assert_eq!(xlsb.sheet.rows[0][0].text, "Hello");
        assert!(!xlsb.sheet.rows[0][0].numeric);
        assert_eq!(xlsb.sheet.rows[0][1].text, "42");
        assert!(xlsb.sheet.rows[0][1].numeric);
    }

    #[test]
    fn legacy_ods_workbook_reads_values_and_drops_hidden_sheets() {
        let bytes = fixtures::ods();
        let book = read_legacy_workbook(Cursor::new(bytes.clone()), 0).unwrap();
        assert_eq!(book.names, vec!["Visible", "Second"]);
        let rows = &book.sheet.rows;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0][0].text, "Hello");
        assert!(!rows[0][0].numeric);
        assert_eq!(rows[0][1].text, "42");
        assert!(rows[0][1].numeric);
        assert_eq!(rows[1][0].text, "3.5");
        assert!(rows[1][0].numeric);

        let second = read_legacy_workbook(Cursor::new(bytes), 1).unwrap();
        assert_eq!(second.index, 1);
        assert_eq!(second.sheet.rows[0][0].text, "Next");

        // Broken and OLE inputs map to the preview's error states.
        assert!(matches!(
            read_legacy_workbook(Cursor::new(b"not a workbook".to_vec()), 0),
            Err(OfficeError::Malformed)
        ));
        let mut ole = OLE_MAGIC.to_vec();
        ole.resize(4096, 0);
        assert!(matches!(
            read_legacy_workbook(Cursor::new(ole), 0),
            Err(OfficeError::Protected)
        ));
    }

    #[test]
    fn document_and_slides_keep_embedded_picture_bytes() {
        let doc = read_document(Cursor::new(fixtures::docx_with_image(
            "Hello",
            fixtures::PNG_1X1,
        )))
        .unwrap();
        assert!(doc.blocks.iter().any(
            |b| matches!(b, Block::Paragraph(s) if s.iter().any(|r| r.text.contains("Hello")))
        ));
        let pictures: Vec<&Picture> = doc
            .blocks
            .iter()
            .filter_map(|b| match b {
                Block::Picture(p) => Some(p),
                _ => None,
            })
            .collect();
        assert_eq!(pictures.len(), 1);
        assert_eq!(pictures[0].format, PictureFormat::Png);
        assert_eq!(&*pictures[0].data, fixtures::PNG_1X1);

        let deck = read_presentation(Cursor::new(fixtures::pptx_with_picture(
            "Title",
            &["Line"],
            fixtures::PNG_1X1,
        )))
        .unwrap();
        assert_eq!(deck.slides.len(), 1);
        assert_eq!(deck.slides[0].title, "Title");
        assert!(deck.slides[0].lines.iter().any(|(_, t)| t == "Line"));
        assert_eq!(deck.slides[0].images.len(), 1);
        assert_eq!(deck.slides[0].images[0].format, PictureFormat::Png);
        assert_eq!(&*deck.slides[0].images[0].data, fixtures::PNG_1X1);
    }
}
