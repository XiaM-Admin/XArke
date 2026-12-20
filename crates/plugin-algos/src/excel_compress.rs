//! Excel workbooks made smaller in place.
//!
//! An `.xlsx` is an OPC zip of XML parts and embedded pictures, and most of its size is either
//! redundancy Excel keeps (empty rows and columns, shared strings nothing points at, a stale
//! calculation chain, a document thumbnail) or pictures stored at print resolution. The right-click
//! "Compress Excel" repacks the package: hidden sheets the user chose to drop, empty rows and
//! columns, text that is only formatting (a number written as text), unreferenced shared strings
//! and re-encoded pictures get smaller while the workbook keeps its layout, formulas and styles.
//!
//! Every part is a candidate for a change, so the package is read into memory and rewritten part
//! by part (`MAX_XLSX_BYTES` caps that). The rewrite goes to a unique
//! `.<name>.<pid>-<n>.xlsx.partial` file next to the source; only when it is smaller does the
//! source become a unique `.bak` and the work file take its name. A failure or a cancelled job
//! deletes the work file, so the original is never left half written, and a rewrite that does not
//! get smaller is dropped (`ExcelCompressSummary::kept_original`) instead of growing the file.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::{self, Cursor, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::{CompressionType, FilterType as PngFilterType, PngEncoder};
use image::imageops::FilterType;
use image::{DynamicImage, GenericImageView as _, ImageEncoder as _, Rgb, RgbImage};
use quick_xml::events::{BytesEnd, BytesStart, BytesText, Event};
use quick_xml::{Reader, Writer};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Most a workbook may be before it is refused: every part is held in memory while it is
/// rewritten, so a bigger file would end in an allocation failure instead of an error.
pub const MAX_XLSX_BYTES: u64 = 512 * 1024 * 1024;

/// Decompressed bytes all parts together may take (a zip bomb otherwise fills the memory).
const MAX_TOTAL_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// What an encrypted (password protected) workbook starts with: an OLE2 compound file header,
/// which is also why such a file never opens as a zip.
const OLE_MAGIC: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];

/// Where the unused rows and columns go.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ExcelTrim {
    /// Leave every row and column where it is.
    #[default]
    None,
    /// Drop the rows and columns after the last cell that holds something; gaps in between stay.
    TailOnly,
    /// Drop every row and column that holds nothing, and renumber what follows.
    AllEmpty,
}

/// How hard embedded pictures are squeezed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExcelImageOptions {
    /// Widest a picture may be; wider ones are scaled down, keeping their aspect ratio.
    /// The caller has already clamped this to a sane range.
    pub max_width: u32,
    /// JPEG quality, 10 to 100.
    pub jpeg_quality: u8,
    /// Turn opaque pictures into JPEG (they are much smaller than the same pixels as PNG).
    pub png_to_jpeg: bool,
}

/// What [`compress_in_place`] does, and how to observe it.
pub struct ExcelOptions<'a> {
    /// Set from another thread to stop before the next stage, sheet or picture.
    pub cancel: &'a AtomicBool,
    /// Called at stage boundaries and after each sheet or picture; never per byte.
    pub progress: &'a (dyn Fn(ExcelProgress) + Sync),
    /// Empty rows and columns to drop.
    pub trim: ExcelTrim,
    /// Turn cells whose text is a plain number into real numbers.
    pub optimize_types: bool,
    /// Keep hidden and very hidden worksheets (the default a rewrite of a file wants).
    pub keep_hidden: bool,
    /// Pictures to recompress; `None` leaves them alone (orphans are still dropped).
    pub image: Option<ExcelImageOptions>,
}

/// Progress of [`compress_in_place`], in bytes, so the app can pass it straight on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExcelProgress {
    /// Bytes handled so far (half of them for the rewrites, half for writing the package back).
    pub done: u64,
    /// Decompressed bytes of every part of the workbook.
    pub total: u64,
    /// Parts, sheets and pictures handled so far.
    pub files: u64,
}

/// What one [`compress_in_place`] changed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExcelCompressStats {
    /// Worksheets carried over.
    pub processed_sheets: usize,
    /// Hidden worksheets dropped.
    pub removed_hidden_sheets: usize,
    /// Rows dropped by trimming.
    pub removed_rows: usize,
    /// Columns dropped by trimming.
    pub removed_cols: usize,
    /// Text cells turned into numbers.
    pub optimized_cells: usize,
    /// Pictures re-encoded.
    pub compressed_images: usize,
    /// Bytes the re-encoded pictures saved.
    pub image_saved_bytes: u64,
    /// Shared strings nothing referred to.
    pub removed_shared_strings: usize,
    /// Pictures no part referred to.
    pub removed_orphan_media: usize,
}

/// What [`compress_in_place`] left on disk.
#[derive(Clone, Debug)]
pub struct ExcelCompressSummary {
    /// What changed inside the workbook.
    pub stats: ExcelCompressStats,
    /// Size of the file before the run.
    pub before: u64,
    /// Size of the file the run left in place (equals `before` when nothing was replaced).
    pub after: u64,
    /// The backup the original was renamed to, when the file was replaced.
    pub backup: Option<PathBuf>,
    /// The rewrite was not smaller, so the original is untouched and no backup was made.
    pub kept_original: bool,
    /// `cancel` stopped the run; the original is untouched and no work file is left.
    pub cancelled: bool,
}

/// Why a workbook could not be compressed.
///
/// Cancelling is not an error: it comes back through [`ExcelCompressSummary::cancelled`] or
/// [`CompressedWorkbook::cancelled`].
#[derive(Debug, thiserror::Error)]
pub enum ExcelCompressError {
    /// The path does not end in `.xlsx`; `.xls` and the container formats are not touched.
    #[error("{} is not an Excel workbook (.xlsx)", .path.display())]
    NotXlsx {
        /// The file that was refused.
        path: PathBuf,
    },
    /// The workbook, or what it decompresses to, is over the limit for an in-memory rewrite.
    #[error("The workbook is too large to compress ({size})")]
    TooLarge {
        /// The size that was refused, already formatted for reading.
        size: String,
    },
    /// The workbook is password protected: it starts with an OLE2 header, not a zip.
    #[error("The workbook is password protected; remove the password first")]
    Encrypted,
    /// The file is not a readable zip: damaged, or not really a workbook.
    #[error("This file is not a readable Excel workbook; it may be damaged")]
    NotZip,
    /// The file could not be read.
    #[error("Couldn't read {}: {source}", .path.display())]
    Read {
        /// The file that was being read.
        path: PathBuf,
        /// Underlying error.
        #[source]
        source: io::Error,
    },
    /// The rewritten package could not be written.
    #[error("Couldn't write the compressed workbook: {source}")]
    Write {
        /// Underlying error.
        #[source]
        source: io::Error,
    },
    /// A part of the package is not the XML the format promises.
    #[error("A part of the workbook could not be rewritten: {detail}")]
    Xml {
        /// What failed, with the XML error that caused it.
        detail: String,
    },
    /// The original could not be renamed to its `.bak`; it is untouched.
    #[error("Couldn't back up the original workbook: {source}")]
    Backup {
        /// Underlying error.
        #[source]
        source: io::Error,
    },
    /// The rewritten package could not take the original's name; the `.bak` was put back.
    #[error("Couldn't replace the workbook: {source}")]
    Replace {
        /// Underlying error.
        #[source]
        source: io::Error,
    },
}

/// What [`compress_bytes`] produced: the rewritten workbook and what changed.
#[derive(Clone, Debug)]
pub struct CompressedWorkbook {
    /// The rewritten `.xlsx` package; empty when `cancelled` is set.
    pub data: Vec<u8>,
    /// What changed inside the workbook.
    pub stats: ExcelCompressStats,
    /// Size of the input bytes.
    pub before: u64,
    /// Size of `data` (equals `before` when `cancelled` is set).
    pub after: u64,
    /// `cancel` stopped the run before the package was written.
    pub cancelled: bool,
}

/// Compresses an `.xlsx` package held in memory, without touching the file system.
///
/// This is the shared algorithm behind the desktop command and the official WASM plugin: the
/// caller compares `after` with `before` (a result that is not smaller should not be written back)
/// and decides where the bytes go. An OLE2 header means the workbook is encrypted; anything else
/// that does not open as a zip is [`ExcelCompressError::NotZip`].
pub fn compress_bytes(
    bytes: &[u8],
    opts: &ExcelOptions<'_>,
) -> Result<CompressedWorkbook, ExcelCompressError> {
    let before = bytes.len() as u64;
    check_size(before)?;

    let mut package = Package::read_bytes(bytes)?;
    let mut progress = Progress::new(opts, package.total_bytes);
    progress.emit();
    let mut stats = ExcelCompressStats::default();
    compress_package(&mut package, opts, &mut stats, &mut progress)?;
    if progress.is_cancelled() {
        return Ok(CompressedWorkbook {
            data: Vec::new(),
            stats,
            before,
            after: before,
            cancelled: true,
        });
    }

    let mut out = Cursor::new(Vec::new());
    let cancelled = write_package(&mut out, &package, &mut progress)?;
    if cancelled {
        return Ok(CompressedWorkbook {
            data: Vec::new(),
            stats,
            before,
            after: before,
            cancelled: true,
        });
    }
    progress.finish();
    let data = out.into_inner();
    let after = data.len() as u64;
    Ok(CompressedWorkbook {
        data,
        stats,
        before,
        after,
        cancelled: false,
    })
}

/// Compresses the workbook at `path` in place, keeping the original as a numbered `.bak`.
///
/// - The package is rewritten into a `.partial` file in the same folder and only replaces `path`
///   when it is smaller; otherwise the file is left as it was and `kept_original` is set.
/// - The original is renamed to `name.xlsx.bak` (or `name.xlsx (2).bak`, ...); an existing backup
///   is never overwritten. If the replace fails, the backup is renamed back.
/// - Every exit path removes the work file, so no `.partial` is left behind.
/// - Fails on anything that is not a readable zip; an OLE2 header means the workbook is encrypted.
pub fn compress_in_place(
    path: &Path,
    opts: &ExcelOptions<'_>,
) -> Result<ExcelCompressSummary, ExcelCompressError> {
    if !has_xlsx_extension(path) {
        return Err(ExcelCompressError::NotXlsx {
            path: path.to_path_buf(),
        });
    }
    let before = fs::metadata(path)
        .map_err(|source| ExcelCompressError::Read {
            path: path.to_path_buf(),
            source,
        })?
        .len();
    check_size(before)?;
    let bytes = fs::read(path).map_err(|source| ExcelCompressError::Read {
        path: path.to_path_buf(),
        source,
    })?;

    let result = compress_bytes(&bytes, opts)?;
    if result.cancelled {
        return Ok(stopped(result.before, result.stats));
    }
    if result.after >= result.before {
        return Ok(kept(result.before, result.stats));
    }
    write_and_replace(&result.data, path, result.before, result.after, result.stats)
}

/// Whether `path` names an `.xlsx` file (case does not matter).
fn has_xlsx_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("xlsx"))
}

/// Refuses a file that is too big to hold in memory while it is rewritten.
fn check_size(len: u64) -> Result<(), ExcelCompressError> {
    if len > MAX_XLSX_BYTES {
        return Err(ExcelCompressError::TooLarge {
            size: format_size(len),
        });
    }
    Ok(())
}

/// The summary of a run that stopped on `cancel`.
const fn stopped(before: u64, stats: ExcelCompressStats) -> ExcelCompressSummary {
    ExcelCompressSummary {
        stats,
        before,
        after: before,
        backup: None,
        kept_original: false,
        cancelled: true,
    }
}

/// The summary of a run whose rewrite would not have been smaller.
const fn kept(before: u64, stats: ExcelCompressStats) -> ExcelCompressSummary {
    ExcelCompressSummary {
        stats,
        before,
        after: before,
        backup: None,
        kept_original: true,
        cancelled: false,
    }
}

// ---------------------------------------------------------------------------
// Progress and cancellation
// ---------------------------------------------------------------------------

/// Byte accounting for [`ExcelOptions::progress`].
///
/// The bar is half about rewriting the parts and half about writing the package back: each part
/// counts once per half, so it moves through both phases instead of jumping to full before the
/// deflate work starts.
struct Progress<'a> {
    cancel: &'a AtomicBool,
    report: &'a (dyn Fn(ExcelProgress) + Sync),
    total: u64,
    rewritten: u64,
    written: u64,
    files: u64,
}

impl<'a> Progress<'a> {
    fn new(opts: &'_ ExcelOptions<'a>, total: u64) -> Self {
        Self {
            cancel: opts.cancel,
            report: opts.progress,
            total,
            rewritten: 0,
            written: 0,
            files: 0,
        }
    }

    fn emit(&self) {
        (self.report)(ExcelProgress {
            done: self.rewritten / 2 + self.written / 2,
            total: self.total,
            files: self.files,
        });
    }

    fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// A part, sheet or picture reached its final content; `bytes` are its original size.
    fn handled(&mut self, bytes: u64) {
        self.rewritten = self.rewritten.saturating_add(bytes);
        self.files += 1;
        self.emit();
    }

    /// `bytes` of the package were written back.
    fn written(&mut self, bytes: u64) {
        self.written = self.written.saturating_add(bytes);
        self.emit();
    }

    /// The package is complete: report it as such whatever the halves added up to.
    fn finish(&mut self) {
        self.rewritten = self.total;
        self.written = self.total;
        self.emit();
    }
}

// ---------------------------------------------------------------------------
// Reading the package
// ---------------------------------------------------------------------------

/// Every part of one workbook, decompressed, in the order the zip listed them.
struct Package {
    /// Part names in zip order; the rewrite keeps it so readers see the layout they expect.
    order: Vec<String>,
    entries: HashMap<String, Vec<u8>>,
    /// Declared decompressed bytes of every part, for the progress bar.
    total_bytes: u64,
}

impl Package {
    /// Reads `bytes` into memory; an OLE2 header means the workbook is password protected.
    fn read_bytes(bytes: &[u8]) -> Result<Self, ExcelCompressError> {
        let mut archive = match ZipArchive::new(Cursor::new(bytes)) {
            Ok(archive) => archive,
            Err(e) => {
                log::debug!("excel compress: input does not open as a zip: {e}");
                return Err(if has_ole_magic(bytes) {
                    ExcelCompressError::Encrypted
                } else {
                    ExcelCompressError::NotZip
                });
            }
        };
        let mut package = Self {
            order: Vec::with_capacity(archive.len()),
            entries: HashMap::with_capacity(archive.len()),
            total_bytes: 0,
        };
        for index in 0..archive.len() {
            let mut entry = archive.by_index(index).map_err(|e| {
                log::debug!("excel compress: part {index} is unreadable: {e}");
                ExcelCompressError::NotZip
            })?;
            if entry.is_dir() {
                continue;
            }
            let name = entry
                .name()
                .map_err(|e| {
                    log::debug!("excel compress: part {index} has no readable name: {e}");
                    ExcelCompressError::NotZip
                })?
                .into_owned();
            package.total_bytes = package.total_bytes.saturating_add(entry.size());
            if package.total_bytes > MAX_TOTAL_BYTES {
                return Err(ExcelCompressError::TooLarge {
                    size: format_size(package.total_bytes),
                });
            }
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes).map_err(|e| {
                log::debug!("excel compress: {name} is unreadable: {e}");
                ExcelCompressError::NotZip
            })?;
            package.order.push(name.clone());
            package.entries.insert(name, bytes);
        }
        Ok(package)
    }

    fn entry(&self, name: &str) -> Option<&[u8]> {
        self.entries.get(name).map(Vec::as_slice)
    }
}

/// Whether the bytes start with the OLE2 compound document header of an encrypted workbook.
fn has_ole_magic(bytes: &[u8]) -> bool {
    bytes.get(..OLE_MAGIC.len()) == Some(OLE_MAGIC.as_slice())
}

/// Formats a byte count for messages, matching the desktop file manager's base-1024 style.
pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if value >= 100.0 {
        format!("{value:.0} {}", UNITS[unit])
    } else if value >= 10.0 {
        format!("{value:.1} {}", UNITS[unit])
    } else {
        format!("{value:.2} {}", UNITS[unit])
    }
}

/// Spreadsheet column letters for a 0-based column index (`0` -> `A`).
fn column_name(index: u32) -> String {
    let mut name = String::new();
    let mut n = index;
    loop {
        name.insert(0, char::from(b'A' + (n % 26) as u8));
        if n < 26 {
            break;
        }
        n = n / 26 - 1;
    }
    name
}

/// The same numbered-name search the core file manager uses (`name.ext`, `name (2).ext`, ...).
fn unique_file_name(stem: &str, extension: &str, mut exists: impl FnMut(&str) -> bool) -> String {
    let first = format!("{stem}.{extension}");
    if !exists(&first) {
        return first;
    }
    let mut number = 2_u32;
    loop {
        let candidate = format!("{stem} ({number}).{extension}");
        if !exists(&candidate) {
            return candidate;
        }
        number = number.wrapping_add(1);
    }
}

// ---------------------------------------------------------------------------
// The stages, in order
// ---------------------------------------------------------------------------

/// Runs every rewrite on the package; the caller writes it back afterwards.
fn compress_package(
    package: &mut Package,
    opts: &ExcelOptions<'_>,
    stats: &mut ExcelCompressStats,
    progress: &mut Progress<'_>,
) -> Result<(), ExcelCompressError> {
    if progress.is_cancelled() {
        return Ok(());
    }
    drop_unwanted_parts(package, opts.keep_hidden, stats, progress)?;
    if progress.is_cancelled() {
        return Ok(());
    }
    compress_pictures(package, opts.image, stats, progress);
    if progress.is_cancelled() {
        return Ok(());
    }
    rewrite_sheets(package, opts, stats, progress)
}

/// Wraps an internal XML failure into the public error.
const fn xml(detail: String) -> ExcelCompressError {
    ExcelCompressError::Xml { detail }
}

/// Drops hidden worksheets (when asked to), the document thumbnail and `calcChain.xml`, together
/// with their relationships, content types and parts.
///
/// Hidden worksheets go only when at least one visible sheet would stay, so a workbook whose
/// sheets are all hidden is never emptied.
fn drop_unwanted_parts(
    package: &mut Package,
    keep_hidden: bool,
    stats: &mut ExcelCompressStats,
    progress: &mut Progress<'_>,
) -> Result<(), ExcelCompressError> {
    let rels_map = package
        .entry("xl/_rels/workbook.xml.rels")
        .map_or_default(parse_workbook_rels);
    let sheets = package
        .entry("xl/workbook.xml")
        .map_or_else(Vec::new, |bytes| parse_workbook_sheets(bytes, &rels_map));

    let mut removed_rids: HashSet<String> = HashSet::new();
    let mut removed_paths: HashSet<String> = HashSet::new();
    if !keep_hidden && !sheets.is_empty() {
        let visible = sheets
            .iter()
            .filter(|sheet| sheet.state.is_empty() || sheet.state == "visible")
            .count();
        if visible > 0 {
            for sheet in &sheets {
                if sheet.state != "hidden" && sheet.state != "veryHidden" {
                    continue;
                }
                removed_rids.insert(sheet.r_id.clone());
                if !sheet.target.is_empty() {
                    removed_paths.insert(sheet.target.clone());
                    if let Some(rels_path) = sheet_rels_path(&sheet.target) {
                        removed_paths.insert(rels_path);
                    }
                }
                stats.removed_hidden_sheets += 1;
            }
        }
    }

    let mut stale: HashSet<String> = HashSet::new();
    for name in package.entries.keys() {
        if name.starts_with("docProps/thumbnail.") {
            stale.insert(name.clone());
        }
    }
    if package.entries.contains_key("xl/calcChain.xml") {
        stale.insert("xl/calcChain.xml".to_owned());
    }
    if removed_rids.is_empty() && stale.is_empty() {
        return Ok(());
    }

    // `definedName`s point at sheets by position, so the survivors have to be renumbered.
    let kept_index: HashMap<usize, usize> = sheets
        .iter()
        .enumerate()
        .filter(|(_, sheet)| !removed_rids.contains(&sheet.r_id))
        .enumerate()
        .map(|(new_index, (old_index, _))| (old_index, new_index))
        .collect();
    if !removed_rids.is_empty()
        && let Some(bytes) = package.entry("xl/workbook.xml")
    {
        let updated =
            remove_hidden_sheets_from_workbook(bytes, &removed_rids, &kept_index).map_err(xml)?;
        package
            .entries
            .insert("xl/workbook.xml".to_owned(), updated);
    }

    let mut rels_to_drop = removed_rids.clone();
    for (rid, target) in &rels_map {
        if target == "xl/calcChain.xml" {
            rels_to_drop.insert(rid.clone());
        }
    }
    if !rels_to_drop.is_empty()
        && let Some(bytes) = package.entry("xl/_rels/workbook.xml.rels")
    {
        let updated = remove_rels_by_ids(bytes, &rels_to_drop).map_err(xml)?;
        package
            .entries
            .insert("xl/_rels/workbook.xml.rels".to_owned(), updated);
    }

    let mut gone = removed_paths;
    gone.extend(stale);
    if let Some(bytes) = package.entry("[Content_Types].xml") {
        let updated = remove_content_type_overrides(bytes, &gone).map_err(xml)?;
        package
            .entries
            .insert("[Content_Types].xml".to_owned(), updated);
    }
    // The package relationships are relative to the package root: the thumbnail is named there,
    // and a relationship to a part that is gone would leave the package invalid.
    if let Some(bytes) = package.entry("_rels/.rels") {
        let ids = relationship_ids_to(bytes, &gone);
        if !ids.is_empty() {
            let updated = remove_rels_by_ids(bytes, &ids).map_err(xml)?;
            package.entries.insert("_rels/.rels".to_owned(), updated);
        }
    }
    for name in &gone {
        if let Some(bytes) = package.entries.remove(name) {
            progress.handled(bytes.len() as u64);
        }
    }
    Ok(())
}

/// The `.rels` part that belongs to `sheet_path` (`xl/worksheets/sheet1.xml`).
fn sheet_rels_path(sheet_path: &str) -> Option<String> {
    let (dir, file) = sheet_path.rsplit_once('/')?;
    Some(format!("{dir}/_rels/{file}.rels"))
}

/// A relationship target as a part name (`worksheets/sheet1.xml` -> `xl/worksheets/sheet1.xml`).
fn normalize_xl_target(target: &str) -> String {
    let target = target.trim_start_matches('/');
    if target.starts_with("xl/") {
        target.to_owned()
    } else {
        format!("xl/{target}")
    }
}

/// A worksheet as `workbook.xml` describes it.
struct SheetMeta {
    /// Relationship id the workbook references it by.
    r_id: String,
    /// `hidden`, `veryHidden` or empty/`visible`.
    state: String,
    /// Part name of the worksheet XML, empty when the relationship is missing.
    target: String,
}

/// Relationship id -> part name, out of `xl/_rels/workbook.xml.rels`.
fn parse_workbook_rels(bytes: &[u8]) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let mut reader = Reader::from_reader(Cursor::new(bytes));
    reader.config_mut().trim_text(false);
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e) | Event::Empty(e)) if e.name().as_ref() == "Relationship" => {
                let mut id = String::new();
                let mut target = String::new();
                for attr in e.attributes().flatten() {
                    match attr.key.as_ref() {
                        "Id" => attr.value.as_ref().clone_into(&mut id),
                        "Target" => attr.value.as_ref().clone_into(&mut target),
                        _ => {}
                    }
                }
                if !id.is_empty() && !target.is_empty() {
                    map.insert(id, normalize_xl_target(&target));
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    map
}

/// The ids of the relationships in a `.rels` part whose `Target` names one of `parts`.
///
/// A target is relative to the part the relationships belong to; the root relationships name
/// package parts directly (`docProps/thumbnail.jpeg`), so the comparison drops a leading slash.
fn relationship_ids_to(bytes: &[u8], parts: &HashSet<String>) -> HashSet<String> {
    let mut ids = HashSet::new();
    let mut reader = Reader::from_reader(Cursor::new(bytes));
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e) | Event::Empty(e)) if e.name().as_ref() == "Relationship" => {
                let mut id = String::new();
                let mut target = String::new();
                for attr in e.attributes().flatten() {
                    match attr.key.as_ref() {
                        "Id" => attr.value.as_ref().clone_into(&mut id),
                        "Target" => attr.value.as_ref().clone_into(&mut target),
                        _ => {}
                    }
                }
                if !id.is_empty() && parts.contains(target.trim_start_matches('/')) {
                    ids.insert(id);
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    ids
}

/// The worksheets `workbook.xml` lists, in tab order.
fn parse_workbook_sheets(bytes: &[u8], rels_map: &HashMap<String, String>) -> Vec<SheetMeta> {
    let mut sheets = Vec::new();
    let mut reader = Reader::from_reader(Cursor::new(bytes));
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e) | Event::Empty(e)) if e.name().as_ref() == "sheet" => {
                let mut r_id = String::new();
                let mut state = String::new();
                for attr in e.attributes().flatten() {
                    match attr.key.as_ref() {
                        "r:id" | "id" => attr.value.as_ref().clone_into(&mut r_id),
                        "state" => attr.value.as_ref().clone_into(&mut state),
                        _ => {}
                    }
                }
                let target = rels_map.get(&r_id).cloned().unwrap_or_default();
                sheets.push(SheetMeta {
                    r_id,
                    state,
                    target,
                });
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    sheets
}

/// Rewrites `workbook.xml` without the sheets whose relationship id is in `removed`, renumbering
/// the `localSheetId` of the names that stay.
fn remove_hidden_sheets_from_workbook(
    bytes: &[u8],
    removed: &HashSet<String>,
    kept_index: &HashMap<usize, usize>,
) -> Result<Vec<u8>, String> {
    let mut reader = Reader::from_reader(Cursor::new(bytes));
    let mut writer = Writer::new(Vec::with_capacity(bytes.len()));
    let mut buf = Vec::new();
    let mut skip_depth = 0_usize;

    loop {
        let event = reader
            .read_event_into(&mut buf)
            .map_err(|e| format!("could not parse xl/workbook.xml: {e}"))?;
        match event {
            Event::Eof => break,
            event if skip_depth > 0 => match event {
                Event::Start(_) => skip_depth += 1,
                Event::End(_) => skip_depth -= 1,
                _ => {}
            },
            Event::Start(e) if e.name().as_ref() == "sheet" => {
                if has_removed_rid(&e, removed) {
                    skip_depth = 1;
                } else {
                    writer.write_event(Event::Start(e)).map_err(xml_write)?;
                }
            }
            Event::Empty(e) if e.name().as_ref() == "sheet" => {
                if !has_removed_rid(&e, removed) {
                    writer.write_event(Event::Empty(e)).map_err(xml_write)?;
                }
            }
            Event::Start(e) if e.name().as_ref() == "definedName" => {
                if let Some(element) = remap_defined_name(&e, kept_index) {
                    writer
                        .write_event(Event::Start(element))
                        .map_err(xml_write)?;
                } else {
                    skip_depth = 1;
                }
            }
            Event::Empty(e) if e.name().as_ref() == "definedName" => {
                if let Some(element) = remap_defined_name(&e, kept_index) {
                    writer
                        .write_event(Event::Empty(element))
                        .map_err(xml_write)?;
                }
            }
            other => writer.write_event(other).map_err(xml_write)?,
        }
        buf.clear();
    }
    Ok(writer.into_inner())
}

/// Whether a `<sheet>` element points at a worksheet that is being dropped.
fn has_removed_rid(element: &BytesStart<'_>, removed: &HashSet<String>) -> bool {
    element.attributes().flatten().any(|attr| {
        matches!(attr.key.as_ref(), "r:id" | "id") && removed.contains(attr.value.as_ref())
    })
}

/// The same `definedName`, with its `localSheetId` renumbered; `None` when its sheet is gone.
fn remap_defined_name(
    element: &BytesStart<'_>,
    kept_index: &HashMap<usize, usize>,
) -> Option<BytesStart<'static>> {
    let mut remapped = BytesStart::new("definedName");
    for attr in element.attributes().flatten() {
        if attr.key.as_ref() == "localSheetId" {
            let old_index = attr.value.as_ref().parse::<usize>().ok()?;
            let new_index = kept_index.get(&old_index)?;
            remapped.push_attribute(("localSheetId", new_index.to_string().as_str()));
        } else {
            remapped.push_attribute(attr);
        }
    }
    Some(remapped)
}

/// Rewrites a relationships part without the relationships whose id is in `removed`.
fn remove_rels_by_ids(bytes: &[u8], removed: &HashSet<String>) -> Result<Vec<u8>, String> {
    let mut reader = Reader::from_reader(Cursor::new(bytes));
    let mut writer = Writer::new(Vec::with_capacity(bytes.len()));
    let mut buf = Vec::new();
    let mut skip_depth = 0_usize;

    loop {
        let event = reader
            .read_event_into(&mut buf)
            .map_err(|e| format!("could not parse a relationships part: {e}"))?;
        match event {
            Event::Eof => break,
            event if skip_depth > 0 => match event {
                Event::Start(_) => skip_depth += 1,
                Event::End(_) => skip_depth -= 1,
                _ => {}
            },
            Event::Start(e) if e.name().as_ref() == "Relationship" => {
                if attr_matches(&e, "Id", removed) {
                    skip_depth = 1;
                } else {
                    writer.write_event(Event::Start(e)).map_err(xml_write)?;
                }
            }
            Event::Empty(e) if e.name().as_ref() == "Relationship" => {
                if !attr_matches(&e, "Id", removed) {
                    writer.write_event(Event::Empty(e)).map_err(xml_write)?;
                }
            }
            other => writer.write_event(other).map_err(xml_write)?,
        }
        buf.clear();
    }
    Ok(writer.into_inner())
}

/// Rewrites `[Content_Types].xml` without the overrides of the parts in `removed`.
fn remove_content_type_overrides(
    bytes: &[u8],
    removed: &HashSet<String>,
) -> Result<Vec<u8>, String> {
    let part_names: HashSet<String> = removed.iter().map(|name| format!("/{name}")).collect();
    let mut reader = Reader::from_reader(Cursor::new(bytes));
    let mut writer = Writer::new(Vec::with_capacity(bytes.len()));
    let mut buf = Vec::new();
    let mut skip_depth = 0_usize;

    loop {
        let event = reader
            .read_event_into(&mut buf)
            .map_err(|e| format!("could not parse [Content_Types].xml: {e}"))?;
        match event {
            Event::Eof => break,
            event if skip_depth > 0 => match event {
                Event::Start(_) => skip_depth += 1,
                Event::End(_) => skip_depth -= 1,
                _ => {}
            },
            Event::Start(e) if e.name().as_ref() == "Override" => {
                if attr_matches(&e, "PartName", &part_names) {
                    skip_depth = 1;
                } else {
                    writer.write_event(Event::Start(e)).map_err(xml_write)?;
                }
            }
            Event::Empty(e) if e.name().as_ref() == "Override" => {
                if !attr_matches(&e, "PartName", &part_names) {
                    writer.write_event(Event::Empty(e)).map_err(xml_write)?;
                }
            }
            other => writer.write_event(other).map_err(xml_write)?,
        }
        buf.clear();
    }
    Ok(writer.into_inner())
}

/// Whether attribute `key` of `element` holds one of `values`.
fn attr_matches(element: &BytesStart<'_>, key: &str, values: &HashSet<String>) -> bool {
    element
        .attributes()
        .flatten()
        .any(|attr| attr.key.as_ref() == key && values.contains(attr.value.as_ref()))
}

/// The error an XML writer returns, as the detail string the public error carries.
fn xml_write(e: io::Error) -> String {
    format!("could not write XML: {e}")
}

// ---------------------------------------------------------------------------
// Worksheets and shared strings
// ---------------------------------------------------------------------------

/// Trims and re-types every worksheet, then drops the shared strings nothing points at.
fn rewrite_sheets(
    package: &mut Package,
    opts: &ExcelOptions<'_>,
    stats: &mut ExcelCompressStats,
    progress: &mut Progress<'_>,
) -> Result<(), ExcelCompressError> {
    let rels_map = package
        .entry("xl/_rels/workbook.xml.rels")
        .map_or_default(parse_workbook_rels);
    let sheets = package
        .entry("xl/workbook.xml")
        .map_or_else(Vec::new, |bytes| parse_workbook_sheets(bytes, &rels_map));
    let shared = package
        .entry("xl/sharedStrings.xml")
        .map_or_default(parse_shared_strings);
    stats.processed_sheets = sheets.len();

    let mut used: BTreeSet<usize> = BTreeSet::new();
    for sheet in &sheets {
        if progress.is_cancelled() {
            return Ok(());
        }
        if sheet.target.is_empty() {
            continue;
        }
        let Some(bytes) = package.entry(&sheet.target).map(<[u8]>::to_vec) else {
            continue;
        };
        let (rewritten, sheet_stats) =
            process_worksheet_xml(&bytes, &shared, opts.trim, opts.optimize_types, &mut used)
                .map_err(xml)?;
        stats.removed_rows += sheet_stats.removed_rows;
        stats.removed_cols += sheet_stats.removed_cols;
        stats.optimized_cells += sheet_stats.optimized_cells;
        progress.handled(bytes.len() as u64);
        package.entries.insert(sheet.target.clone(), rewritten);
    }

    if shared.is_empty() || used.len() >= shared.len() {
        return Ok(());
    }
    let Some(strings) = package.entry("xl/sharedStrings.xml").map(<[u8]>::to_vec) else {
        return Ok(());
    };
    let (pruned, old_to_new, dropped) = prune_shared_strings_xml(&strings, &used).map_err(xml)?;
    if dropped == 0 {
        return Ok(());
    }
    stats.removed_shared_strings = dropped;
    package
        .entries
        .insert("xl/sharedStrings.xml".to_owned(), pruned);
    for sheet in &sheets {
        if sheet.target.is_empty() {
            continue;
        }
        let Some(bytes) = package.entry(&sheet.target).map(<[u8]>::to_vec) else {
            continue;
        };
        let remapped = remap_sheet_shared_string_indices(&bytes, &old_to_new).map_err(xml)?;
        package.entries.insert(sheet.target.clone(), remapped);
    }
    Ok(())
}

/// The plain text of every `<si>`, in order.
fn parse_shared_strings(bytes: &[u8]) -> Vec<String> {
    let mut strings = Vec::new();
    let mut reader = Reader::from_reader(Cursor::new(bytes));
    let mut buf = Vec::new();
    let mut in_item = false;
    let mut in_text = false;
    let mut current = String::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => match e.name().as_ref() {
                "si" => {
                    in_item = true;
                    current.clear();
                }
                "t" if in_item => in_text = true,
                _ => {}
            },
            Ok(Event::End(e)) => match e.name().as_ref() {
                "si" if in_item => {
                    in_item = false;
                    strings.push(std::mem::take(&mut current));
                }
                "t" => in_text = false,
                _ => {}
            },
            Ok(Event::Text(e)) if in_item && in_text => {
                current.push_str(e.as_ref());
            }
            Ok(Event::GeneralRef(e)) if in_item && in_text => {
                append_entity_ref(&e, &mut current);
            }
            Ok(Event::CData(e)) if in_item && in_text => {
                current.push_str(e.as_ref());
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    strings
}

/// Rebuilds `sharedStrings.xml` with only the entries in `used`, returning the new part, the old
/// index of each survivor and how many were dropped.
#[allow(
    clippy::type_complexity,
    reason = "the new part, the index map and the drop count, which the caller uses apart"
)]
fn prune_shared_strings_xml(
    bytes: &[u8],
    used: &BTreeSet<usize>,
) -> Result<(Vec<u8>, HashMap<usize, usize>, usize), String> {
    let mut reader = Reader::from_reader(Cursor::new(bytes));
    let mut writer = Writer::new(Vec::with_capacity(bytes.len()));
    let mut buf = Vec::new();
    let mut old_index = 0_usize;
    let mut new_index = 0_usize;
    let mut old_to_new: HashMap<usize, usize> = HashMap::new();
    let mut dropped = 0_usize;
    let mut skip_depth = 0_usize;

    loop {
        let event = reader
            .read_event_into(&mut buf)
            .map_err(|e| format!("could not parse xl/sharedStrings.xml: {e}"))?;
        match event {
            Event::Eof => break,
            event if skip_depth > 0 => match event {
                Event::Start(_) => skip_depth += 1,
                Event::End(_) => skip_depth -= 1,
                _ => {}
            },
            Event::Start(e) if e.name().as_ref() == "sst" => {
                let mut root = BytesStart::new("sst");
                let count = used.len().to_string();
                for attr in e.attributes().flatten() {
                    match attr.key.as_ref() {
                        "count" => root.push_attribute(("count", count.as_str())),
                        "uniqueCount" => root.push_attribute(("uniqueCount", count.as_str())),
                        _ => root.push_attribute(attr),
                    }
                }
                writer.write_event(Event::Start(root)).map_err(xml_write)?;
            }
            Event::Start(e) if e.name().as_ref() == "si" => {
                if used.contains(&old_index) {
                    old_to_new.insert(old_index, new_index);
                    new_index += 1;
                    writer.write_event(Event::Start(e)).map_err(xml_write)?;
                } else {
                    dropped += 1;
                    skip_depth = 1;
                }
                old_index += 1;
            }
            Event::Empty(e) if e.name().as_ref() == "si" => {
                if used.contains(&old_index) {
                    old_to_new.insert(old_index, new_index);
                    new_index += 1;
                    writer.write_event(Event::Empty(e)).map_err(xml_write)?;
                } else {
                    dropped += 1;
                }
                old_index += 1;
            }
            other => writer.write_event(other).map_err(xml_write)?,
        }
        buf.clear();
    }
    Ok((writer.into_inner(), old_to_new, dropped))
}

/// Rewrites the `t="s"` cells of one sheet so their index points at the pruned table.
fn remap_sheet_shared_string_indices(
    bytes: &[u8],
    old_to_new: &HashMap<usize, usize>,
) -> Result<Vec<u8>, String> {
    let mut reader = Reader::from_reader(Cursor::new(bytes));
    let mut writer = Writer::new(Vec::with_capacity(bytes.len()));
    let mut buf = Vec::new();
    let mut in_string_cell = false;
    let mut in_value = false;

    loop {
        let event = reader
            .read_event_into(&mut buf)
            .map_err(|e| format!("could not parse a worksheet while remapping strings: {e}"))?;
        match event {
            Event::Eof => break,
            Event::Start(e) if e.name().as_ref() == "c" => {
                in_string_cell = attr_string(&e, "t").as_deref() == Some("s");
                writer.write_event(Event::Start(e)).map_err(xml_write)?;
            }
            Event::End(e) if e.name().as_ref() == "c" => {
                in_string_cell = false;
                in_value = false;
                writer.write_event(Event::End(e)).map_err(xml_write)?;
            }
            Event::Start(e) if in_string_cell && e.name().as_ref() == "v" => {
                in_value = true;
                writer.write_event(Event::Start(e)).map_err(xml_write)?;
            }
            Event::End(e) if in_string_cell && e.name().as_ref() == "v" => {
                in_value = false;
                writer.write_event(Event::End(e)).map_err(xml_write)?;
            }
            Event::Text(e) if in_string_cell && in_value => {
                let old = e.as_ref().trim().parse::<usize>().ok();
                match old.and_then(|index| old_to_new.get(&index)) {
                    Some(&new_index) => {
                        let text = new_index.to_string();
                        writer
                            .write_event(Event::Text(BytesText::new(&text)))
                            .map_err(xml_write)?;
                    }
                    None => writer.write_event(Event::Text(e)).map_err(xml_write)?,
                }
            }
            other => writer.write_event(other).map_err(xml_write)?,
        }
        buf.clear();
    }
    Ok(writer.into_inner())
}

// ---------------------------------------------------------------------------
// One worksheet: trimming, renumbering, type optimisation
// ---------------------------------------------------------------------------

/// What one worksheet lost.
struct SheetXmlStats {
    removed_rows: usize,
    removed_cols: usize,
    optimized_cells: usize,
}

/// Rewrites one worksheet XML: empty rows and columns per `trim`, the references, the `<col>`
/// definitions and the merged ranges that follow them, and text cells that are really numbers.
///
/// Two passes: the first finds which rows and columns hold something, the second streams the
/// sheet through quick-xml, so a large sheet is never built as a tree.
#[allow(
    clippy::too_many_lines,
    reason = "one pass over the sheet XML, kept in the order the elements come"
)]
fn process_worksheet_xml(
    bytes: &[u8],
    shared_strings: &[String],
    trim: ExcelTrim,
    optimize_types: bool,
    used_strings: &mut BTreeSet<usize>,
) -> Result<(Vec<u8>, SheetXmlStats), String> {
    let (data_rows, data_cols, max_seen_row, max_seen_col) =
        scan_sheet_for_content(bytes, shared_strings, trim)?;

    let do_trim = trim != ExcelTrim::None && !data_rows.is_empty() && !data_cols.is_empty();
    let max_data_row = data_rows.iter().copied().max().unwrap_or(0);
    let max_data_col = data_cols.iter().copied().max().unwrap_or(0);
    let (row_map, col_map, kept_rows, kept_cols) = match (do_trim, trim) {
        (true, ExcelTrim::TailOnly) => (
            (1..=max_data_row).map(|row| (row, row)).collect(),
            (1..=max_data_col).map(|col| (col, col)).collect(),
            max_data_row as usize,
            max_data_col as usize,
        ),
        (true, ExcelTrim::AllEmpty) => (
            data_rows
                .iter()
                .enumerate()
                .map(|(index, &row)| (row, (index + 1) as u32))
                .collect(),
            data_cols
                .iter()
                .enumerate()
                .map(|(index, &col)| (col, (index + 1) as u32))
                .collect(),
            data_rows.len(),
            data_cols.len(),
        ),
        _ => (HashMap::new(), HashMap::new(), 0, 0),
    };
    let removed_rows = if do_trim {
        (max_seen_row as usize).saturating_sub(kept_rows)
    } else {
        0
    };
    let removed_cols = if do_trim {
        (max_seen_col as usize).saturating_sub(kept_cols)
    } else {
        0
    };

    let mut reader = Reader::from_reader(Cursor::new(bytes));
    let mut writer = Writer::new(Vec::with_capacity(bytes.len()));
    let mut buf = Vec::new();
    let mut optimized_cells = 0_usize;

    let mut in_sheet_data = false;
    let mut in_cols = false;
    let mut in_merge_cells = false;
    let mut merges: Vec<String> = Vec::new();

    let mut old_row = 0_u32;
    let mut new_row = 0_u32;
    let mut skip_row_depth = 0_usize;
    let mut auto_col = 0_u32;

    loop {
        let event = reader
            .read_event_into(&mut buf)
            .map_err(|e| format!("could not parse a worksheet: {e}"))?;
        match event {
            Event::Eof => break,
            event if skip_row_depth > 0 => match event {
                Event::Start(_) => skip_row_depth += 1,
                Event::End(_) => skip_row_depth -= 1,
                _ => {}
            },
            Event::Empty(e) if do_trim && e.name().as_ref() == "dimension" => {
                let mut dimension = BytesStart::new("dimension");
                let new_ref = format!("A1:{}{kept_rows}", col_letters(kept_cols as u32));
                dimension.push_attribute(("ref", new_ref.as_str()));
                writer
                    .write_event(Event::Empty(dimension))
                    .map_err(xml_write)?;
            }
            Event::Start(e) if do_trim && e.name().as_ref() == "cols" => {
                in_cols = true;
                writer.write_event(Event::Start(e)).map_err(xml_write)?;
            }
            Event::End(e) if in_cols && e.name().as_ref() == "cols" => {
                in_cols = false;
                writer.write_event(Event::End(e)).map_err(xml_write)?;
            }
            Event::Empty(e) if in_cols && e.name().as_ref() == "col" => {
                rewrite_col_element(&e, &col_map, &mut writer)?;
            }
            Event::Start(e) if do_trim && e.name().as_ref() == "mergeCells" => {
                in_merge_cells = true;
                merges.clear();
            }
            Event::Empty(e) if in_merge_cells && e.name().as_ref() == "mergeCell" => {
                if let Some(original) = attr_string(&e, "ref")
                    && let Some(remapped) = remap_merge_ref(&original, &col_map, &row_map)
                {
                    merges.push(remapped);
                }
            }
            Event::End(e) if in_merge_cells && e.name().as_ref() == "mergeCells" => {
                in_merge_cells = false;
                if !merges.is_empty() {
                    let mut start = BytesStart::new("mergeCells");
                    let count = merges.len().to_string();
                    start.push_attribute(("count", count.as_str()));
                    writer.write_event(Event::Start(start)).map_err(xml_write)?;
                    for reference in &merges {
                        let mut merge = BytesStart::new("mergeCell");
                        merge.push_attribute(("ref", reference.as_str()));
                        writer.write_event(Event::Empty(merge)).map_err(xml_write)?;
                    }
                    writer
                        .write_event(Event::End(BytesEnd::new("mergeCells")))
                        .map_err(xml_write)?;
                }
            }
            Event::Start(e) if e.name().as_ref() == "sheetData" => {
                in_sheet_data = true;
                writer.write_event(Event::Start(e)).map_err(xml_write)?;
            }
            Event::End(e) if in_sheet_data && e.name().as_ref() == "sheetData" => {
                in_sheet_data = false;
                writer.write_event(Event::End(e)).map_err(xml_write)?;
            }
            Event::Start(e) if in_sheet_data && e.name().as_ref() == "row" => {
                old_row = attr_u32(&e, "r").unwrap_or(old_row + 1);
                auto_col = 0;
                if do_trim {
                    if let Some(&mapped) = row_map.get(&old_row) {
                        new_row = mapped;
                        let row = rewrite_row_start(&e, mapped);
                        writer.write_event(Event::Start(row)).map_err(xml_write)?;
                    } else {
                        skip_row_depth = 1;
                    }
                } else {
                    new_row = old_row;
                    writer.write_event(Event::Start(e)).map_err(xml_write)?;
                }
            }
            Event::Empty(e) if in_sheet_data && e.name().as_ref() == "row" => {
                old_row = attr_u32(&e, "r").unwrap_or(old_row + 1);
                auto_col = 0;
                if do_trim {
                    if let Some(&mapped) = row_map.get(&old_row) {
                        let row = rewrite_row_start(&e, mapped);
                        writer.write_event(Event::Empty(row)).map_err(xml_write)?;
                    }
                } else {
                    writer.write_event(Event::Empty(e)).map_err(xml_write)?;
                }
            }
            Event::Empty(e) if in_sheet_data && e.name().as_ref() == "c" => {
                let (old_col, _) = extract_cell_coords(&e, old_row, &mut auto_col);
                if do_trim {
                    if let Some(&mapped) = col_map.get(&old_col) {
                        let cell = rewrite_cell_ref(&e, mapped, new_row, false);
                        writer.write_event(Event::Empty(cell)).map_err(xml_write)?;
                    }
                } else {
                    writer.write_event(Event::Empty(e)).map_err(xml_write)?;
                }
            }
            Event::Start(e) if in_sheet_data && e.name().as_ref() == "c" => {
                let (old_col, _) = extract_cell_coords(&e, old_row, &mut auto_col);
                let children = capture_subtree(&mut reader)?;
                // A cell in a trimmed column goes with it.
                let dropped = do_trim && !col_map.contains_key(&old_col);
                if !dropped {
                    let target_col = if do_trim { col_map[&old_col] } else { old_col };
                    let (converted, string_index) = inspect_and_optimize_cell_subtree(
                        &e,
                        &children,
                        shared_strings,
                        optimize_types,
                    );
                    if let Some(number) = converted {
                        optimized_cells += 1;
                        let cell = rewrite_cell_ref(&e, target_col, new_row, true);
                        writer.write_event(Event::Start(cell)).map_err(xml_write)?;
                        writer
                            .write_event(Event::Start(BytesStart::new("v")))
                            .map_err(xml_write)?;
                        writer
                            .write_event(Event::Text(BytesText::new(&number)))
                            .map_err(xml_write)?;
                        writer
                            .write_event(Event::End(BytesEnd::new("v")))
                            .map_err(xml_write)?;
                        writer
                            .write_event(Event::End(BytesEnd::new("c")))
                            .map_err(xml_write)?;
                    } else {
                        if let Some(index) = string_index {
                            used_strings.insert(index);
                        }
                        let cell = if do_trim {
                            rewrite_cell_ref(&e, target_col, new_row, false)
                        } else {
                            e.into_owned()
                        };
                        writer.write_event(Event::Start(cell)).map_err(xml_write)?;
                        for child in children {
                            writer.write_event(child).map_err(xml_write)?;
                        }
                        writer
                            .write_event(Event::End(BytesEnd::new("c")))
                            .map_err(xml_write)?;
                    }
                }
            }
            other => {
                if !in_merge_cells {
                    writer.write_event(other).map_err(xml_write)?;
                }
            }
        }
        buf.clear();
    }

    Ok((
        writer.into_inner(),
        SheetXmlStats {
            removed_rows,
            removed_cols,
            optimized_cells,
        },
    ))
}

/// First pass: which rows and columns hold something, and the highest row and column the sheet
/// mentions at all (cells that are empty still count for the "removed" statistics).
#[allow(
    clippy::too_many_lines,
    reason = "the cell state machine the second pass relies on"
)]
fn scan_sheet_for_content(
    bytes: &[u8],
    shared_strings: &[String],
    trim: ExcelTrim,
) -> Result<(BTreeSet<u32>, BTreeSet<u32>, u32, u32), String> {
    let mut rows: BTreeSet<u32> = BTreeSet::new();
    let mut cols: BTreeSet<u32> = BTreeSet::new();
    let mut max_row = 0_u32;
    let mut max_col = 0_u32;
    if trim == ExcelTrim::None {
        return Ok((rows, cols, max_row, max_col));
    }

    let mut reader = Reader::from_reader(Cursor::new(bytes));
    let mut buf = Vec::new();
    let mut in_sheet_data = false;
    let mut row_number = 0_u32;
    let mut cell_row = 0_u32;
    let mut cell_col = 0_u32;
    let mut cell_type = String::new();
    let mut in_cell = false;
    let mut in_value = false;
    let mut in_text = false;
    let mut has_formula = false;
    let mut value = String::new();
    let mut auto_col = 0_u32;

    loop {
        match reader
            .read_event_into(&mut buf)
            .map_err(|e| format!("could not scan a worksheet: {e}"))?
        {
            Event::Eof => break,
            Event::Start(e) => match e.name().as_ref() {
                "sheetData" => in_sheet_data = true,
                "row" if in_sheet_data => {
                    row_number = attr_u32(&e, "r").unwrap_or(row_number + 1);
                    max_row = max_row.max(row_number);
                    auto_col = 0;
                }
                "c" if in_sheet_data => {
                    in_cell = true;
                    has_formula = false;
                    value.clear();
                    cell_type.clear();
                    let (col, row) = extract_cell_coords(&e, row_number, &mut auto_col);
                    cell_col = col;
                    cell_row = row;
                    max_col = max_col.max(col);
                    max_row = max_row.max(row);
                    if let Some(kind) = attr_string(&e, "t") {
                        cell_type = kind;
                    }
                }
                "f" if in_cell => has_formula = true,
                "v" if in_cell => in_value = true,
                "t" if in_cell => in_text = true,
                _ => {}
            },
            Event::Empty(e) => match e.name().as_ref() {
                "row" if in_sheet_data => {
                    let row = attr_u32(&e, "r").unwrap_or(row_number + 1);
                    row_number = row;
                    max_row = max_row.max(row);
                }
                "c" if in_sheet_data => {
                    let (col, row) = extract_cell_coords(&e, row_number, &mut auto_col);
                    max_col = max_col.max(col);
                    max_row = max_row.max(row);
                }
                "f" if in_cell => has_formula = true,
                _ => {}
            },
            Event::End(e) => match e.name().as_ref() {
                "sheetData" => in_sheet_data = false,
                "c" if in_cell => {
                    in_cell = false;
                    in_value = false;
                    in_text = false;
                    let holds_something = if has_formula {
                        true
                    } else if cell_type == "s" {
                        value
                            .trim()
                            .parse::<usize>()
                            .ok()
                            .and_then(|index| shared_strings.get(index))
                            .is_some_and(|text| !text.trim().is_empty())
                    } else {
                        !value.trim().is_empty()
                    };
                    if holds_something {
                        rows.insert(cell_row);
                        cols.insert(cell_col);
                    }
                }
                "v" => in_value = false,
                "t" => in_text = false,
                _ => {}
            },
            Event::Text(e) if in_cell && (in_value || in_text) => {
                value.push_str(e.as_ref());
            }
            Event::GeneralRef(e) if in_cell && (in_value || in_text) => {
                append_entity_ref(&e, &mut value);
            }
            Event::CData(e) if in_cell && (in_value || in_text) => {
                value.push_str(e.as_ref());
            }
            _ => {}
        }
        buf.clear();
    }
    Ok((rows, cols, max_row, max_col))
}

/// The events between a `<c>` start and its end, owned so they outlive the reader's buffer.
fn capture_subtree(reader: &mut Reader<Cursor<&[u8]>>) -> Result<Vec<Event<'static>>, String> {
    let mut events = Vec::new();
    let mut depth = 1_usize;
    let mut buf = Vec::new();
    loop {
        let event = reader
            .read_event_into(&mut buf)
            .map_err(|e| format!("could not read a cell's children: {e}"))?;
        match event {
            Event::Eof => break,
            Event::Start(e) => {
                depth += 1;
                events.push(Event::Start(e.into_owned()));
            }
            Event::End(e) => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
                events.push(Event::End(e.into_owned()));
            }
            other => events.push(other.into_owned()),
        }
        buf.clear();
    }
    Ok(events)
}

/// The number a text cell should become, when it safely can, and the shared string it used.
///
/// Formulas are never touched, and only cells the format marks as text (`s`, `inlineStr`, `str`)
/// are considered: a number cell keeps whatever it holds.
fn inspect_and_optimize_cell_subtree(
    start: &BytesStart<'_>,
    subtree: &[Event<'static>],
    shared_strings: &[String],
    optimize_types: bool,
) -> (Option<String>, Option<usize>) {
    let cell_type = attr_string(start, "t").unwrap_or_default();
    if cell_type != "s" && cell_type != "inlineStr" && cell_type != "str" {
        return (None, None);
    }

    let mut has_formula = false;
    let mut in_value = false;
    let mut in_text = false;
    let mut value = String::new();
    for event in subtree {
        match event {
            Event::Start(e) => match e.name().as_ref() {
                "f" => has_formula = true,
                "v" => in_value = true,
                "t" => in_text = true,
                _ => {}
            },
            Event::Empty(e) if e.name().as_ref() == "f" => has_formula = true,
            Event::End(e) => match e.name().as_ref() {
                "v" => in_value = false,
                "t" => in_text = false,
                _ => {}
            },
            Event::Text(e) if in_value || in_text => value.push_str(e.as_ref()),
            Event::GeneralRef(e) if in_value || in_text => append_entity_ref(e, &mut value),
            Event::CData(e) if in_value || in_text => value.push_str(e.as_ref()),
            _ => {}
        }
    }

    let string_index = if cell_type == "s" {
        value.trim().parse::<usize>().ok()
    } else {
        None
    };
    if has_formula || !optimize_types {
        return (None, string_index);
    }
    let text = if let Some(index) = string_index {
        match shared_strings.get(index) {
            Some(text) => text.as_str(),
            None => return (None, string_index),
        }
    } else {
        value.as_str()
    };
    match try_parse_numeric(text) {
        Some(NumericValue::Int(number)) => (Some(number.to_string()), None),
        Some(NumericValue::Float(number)) => (Some(number.to_string()), None),
        None => (None, string_index),
    }
}

/// The same `<row>`, with its number replaced.
fn rewrite_row_start(element: &BytesStart<'_>, row: u32) -> BytesStart<'static> {
    let mut out = BytesStart::new("row");
    let number = row.to_string();
    let mut wrote = false;
    for attr in element.attributes().flatten() {
        if attr.key.as_ref() == "r" {
            out.push_attribute(("r", number.as_str()));
            wrote = true;
        } else {
            out.push_attribute(attr);
        }
    }
    if !wrote {
        out.push_attribute(("r", number.as_str()));
    }
    out
}

/// The same `<c>`, with its reference moved to `col`/`row`; `strip_type` turns it into a number.
fn rewrite_cell_ref(
    element: &BytesStart<'_>,
    col: u32,
    row: u32,
    strip_type: bool,
) -> BytesStart<'static> {
    let mut out = BytesStart::new("c");
    let reference = format!("{}{}", col_letters(col), row);
    let mut wrote = false;
    for attr in element.attributes().flatten() {
        if attr.key.as_ref() == "r" {
            out.push_attribute(("r", reference.as_str()));
            wrote = true;
        } else if strip_type && attr.key.as_ref() == "t" {
            // A number is the default type, so the text marker goes.
        } else {
            out.push_attribute(attr);
        }
    }
    if !wrote {
        out.push_attribute(("r", reference.as_str()));
    }
    out
}

/// One `<col>` definition, split into the ranges the surviving columns now form.
fn rewrite_col_element(
    element: &BytesStart<'_>,
    col_map: &HashMap<u32, u32>,
    writer: &mut Writer<Vec<u8>>,
) -> Result<(), String> {
    let min = attr_u32(element, "min").unwrap_or(1);
    let max = attr_u32(element, "max").unwrap_or(min);
    let mut mapped: Vec<u32> = (min..=max)
        .filter_map(|col| col_map.get(&col).copied())
        .collect();
    if mapped.is_empty() {
        return Ok(());
    }
    mapped.sort_unstable();

    let mut ranges: Vec<(u32, u32)> = Vec::new();
    let mut first = mapped[0];
    let mut last = mapped[0];
    for &col in &mapped[1..] {
        if col == last + 1 {
            last = col;
        } else {
            ranges.push((first, last));
            first = col;
            last = col;
        }
    }
    ranges.push((first, last));

    for (range_min, range_max) in ranges {
        let mut out = BytesStart::new("col");
        let min_text = range_min.to_string();
        let max_text = range_max.to_string();
        for attr in element.attributes().flatten() {
            match attr.key.as_ref() {
                "min" => out.push_attribute(("min", min_text.as_str())),
                "max" => out.push_attribute(("max", max_text.as_str())),
                _ => out.push_attribute(attr),
            }
        }
        writer.write_event(Event::Empty(out)).map_err(xml_write)?;
    }
    Ok(())
}

/// A merged range, moved onto the columns and rows that survived; `None` when none did.
fn remap_merge_ref(
    reference: &str,
    col_map: &HashMap<u32, u32>,
    row_map: &HashMap<u32, u32>,
) -> Option<String> {
    let ((c1, r1), (c2, r2)) = parse_range_ref(reference)?;
    let (col_low, col_high) = (c1.min(c2), c1.max(c2));
    let (row_low, row_high) = (r1.min(r2), r1.max(r2));
    let kept_cols: Vec<u32> = (col_low..=col_high)
        .filter_map(|col| col_map.get(&col).copied())
        .collect();
    let kept_rows: Vec<u32> = (row_low..=row_high)
        .filter_map(|row| row_map.get(&row).copied())
        .collect();
    if kept_cols.is_empty() || kept_rows.is_empty() {
        return None;
    }
    let first_col = *kept_cols.iter().min()?;
    let last_col = *kept_cols.iter().max()?;
    let first_row = *kept_rows.iter().min()?;
    let last_row = *kept_rows.iter().max()?;
    Some(format!(
        "{}{}:{}{}",
        col_letters(first_col),
        first_row,
        col_letters(last_col),
        last_row
    ))
}

/// A cell's coordinates: its `r` attribute, or the next column of the current row.
fn extract_cell_coords(element: &BytesStart<'_>, row: u32, auto_col: &mut u32) -> (u32, u32) {
    if let Some(reference) = attr_string(element, "r")
        && let Some((col, row)) = parse_cell_ref(&reference)
    {
        *auto_col = col;
        return (col, row);
    }
    *auto_col += 1;
    (*auto_col, row)
}

/// An attribute's value, if the element has it.
fn attr_string(element: &BytesStart<'_>, key: &str) -> Option<String> {
    element
        .attributes()
        .flatten()
        .find(|attr| attr.key.as_ref() == key)
        .map(|attr| attr.value.as_ref().to_owned())
}

/// An attribute as a number, if it has it and it parses.
fn attr_u32(element: &BytesStart<'_>, key: &str) -> Option<u32> {
    attr_string(element, key)?.parse::<u32>().ok()
}

/// Appends the character of an entity reference (`&amp;`, `&#65;`).
fn append_entity_ref(reference: &quick_xml::events::BytesRef<'_>, out: &mut String) {
    if let Ok(Some(character)) = reference.resolve_char_ref() {
        out.push(character);
        return;
    }
    match reference.as_ref() {
        "lt" => out.push('<'),
        "gt" => out.push('>'),
        "amp" => out.push('&'),
        "apos" => out.push('\''),
        "quot" => out.push('"'),
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Cell references and text that is a number
// ---------------------------------------------------------------------------

/// Excel column letters for a 1-based column number (1 -> "A", 27 -> "AA").
fn col_letters(col: u32) -> String {
    column_name(col.saturating_sub(1))
}

/// 1-based column number for Excel letters ("A" -> 1, "AA" -> 27).
fn letters_to_col(letters: &str) -> Option<u32> {
    if letters.is_empty() {
        return None;
    }
    let mut col: u32 = 0;
    for byte in letters.bytes() {
        let upper = byte.to_ascii_uppercase();
        if !upper.is_ascii_uppercase() {
            return None;
        }
        col = col
            .checked_mul(26)?
            .checked_add(u32::from(upper - b'A' + 1))?;
    }
    Some(col)
}

/// A cell reference as 1-based (column, row): "AB12" -> (28, 12).
fn parse_cell_ref(reference: &str) -> Option<(u32, u32)> {
    let split = reference.find(|c: char| c.is_ascii_digit())?;
    if split == 0 {
        return None;
    }
    let (letters, digits) = reference.split_at(split);
    let col = letters_to_col(letters)?;
    let row = digits.parse::<u32>().ok()?;
    if row == 0 {
        return None;
    }
    Some((col, row))
}

/// A range as its two corners: "A1:C5" or "A1" -> ((1, 1), (3, 5)).
fn parse_range_ref(reference: &str) -> Option<((u32, u32), (u32, u32))> {
    if let Some((left, right)) = reference.split_once(':') {
        return Some((parse_cell_ref(left.trim())?, parse_cell_ref(right.trim())?));
    }
    let corner = parse_cell_ref(reference.trim())?;
    Some((corner, corner))
}

/// A text cell that turned out to hold a number.
enum NumericValue {
    Int(i64),
    Float(f64),
}

/// The number a text cell holds, when turning it into one loses nothing.
///
/// Rejected on purpose:
/// - anything but digits, one leading `-` and at most one `.` ("1e3", "1,5", "(7)", "12 "),
/// - a leading zero ("00123", "050000", "00.5"): those are codes, not quantities,
/// - more than 15 significant digits (an 18-digit order number would lose its last digits
///   through Excel's doubles and then show in scientific notation).
fn try_parse_numeric(raw: &str) -> Option<NumericValue> {
    let value = raw.trim();
    if value.is_empty() {
        return None;
    }
    let unsigned = value.strip_prefix('-').unwrap_or(value);
    if unsigned.is_empty() {
        return None;
    }
    if let Some((whole, fraction)) = unsigned.split_once('.') {
        if whole.is_empty() || fraction.is_empty() {
            return None;
        }
        if !whole.bytes().all(|b| b.is_ascii_digit())
            || !fraction.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        if whole.len() > 1 && whole.starts_with('0') {
            return None;
        }
        let significant =
            whole.trim_start_matches('0').len() + fraction.trim_end_matches('0').len();
        if significant > 15 {
            return None;
        }
        let parsed = value.parse::<f64>().ok()?;
        return parsed.is_finite().then_some(NumericValue::Float(parsed));
    }
    if !unsigned.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if unsigned.len() > 1 && unsigned.starts_with('0') {
        return None;
    }
    if unsigned.len() > 15 {
        return None;
    }
    value.parse::<i64>().ok().map(NumericValue::Int)
}

// ---------------------------------------------------------------------------
// Pictures
// ---------------------------------------------------------------------------

/// Where embedded pictures live inside the package.
const MEDIA_PREFIX: &str = "xl/media/";

/// The package's content type table, which never references a media part by name.
const CONTENT_TYPES: &str = "[Content_Types].xml";

/// Drops pictures nothing refers to, then re-encodes the rest per `image`.
///
/// A picture whose re-encode did not get smaller keeps its bytes: unlike the tool this was ported
/// from, such a picture is not counted as compressed either.
fn compress_pictures(
    package: &mut Package,
    image: Option<ExcelImageOptions>,
    stats: &mut ExcelCompressStats,
    progress: &mut Progress<'_>,
) {
    stats.removed_orphan_media = remove_orphan_media(&mut package.entries);
    let Some(image) = image else {
        return;
    };
    let media: Vec<String> = package
        .entries
        .keys()
        .filter(|name| name.starts_with(MEDIA_PREFIX))
        .cloned()
        .collect();
    let mut renames: Vec<(String, String)> = Vec::new();
    for key in media {
        if progress.is_cancelled() {
            return;
        }
        let Some(bytes) = package.entry(&key).map(<[u8]>::to_vec) else {
            continue;
        };
        let original_size = bytes.len() as u64;
        if let Some(outcome) = recompress(&key, &bytes, image) {
            let new_key = replace_file_name(&key, &outcome.name);
            if new_key == key {
                package.entries.insert(key, outcome.data);
                stats.compressed_images += 1;
                stats.image_saved_bytes += outcome.saved;
            } else if package.entries.contains_key(&new_key) {
                // Another part already uses the new name: keeping both would break a reference.
            } else {
                let old_name = file_name_of(&key).to_owned();
                package.entries.remove(&key);
                package.entries.insert(new_key, outcome.data);
                renames.push((old_name, outcome.name));
                stats.compressed_images += 1;
                stats.image_saved_bytes += outcome.saved;
            }
        }
        progress.handled(original_size);
    }
    for (old_name, new_name) in renames {
        update_xml_refs(&mut package.entries, &old_name, &new_name);
        update_content_types(
            &mut package.entries,
            &extension_of(&old_name),
            &extension_of(&new_name),
        );
    }
}

/// One picture that came out smaller.
struct MediaOutcome {
    data: Vec<u8>,
    /// New file name inside `xl/media/`; the stem stays, the extension may change.
    name: String,
    saved: u64,
}

/// Re-encodes one picture, or `None` when that would not make it smaller.
fn recompress(key: &str, bytes: &[u8], image: ExcelImageOptions) -> Option<MediaOutcome> {
    let (stem, raw_extension) = file_name_of(key).rsplit_once('.')?;
    let extension = raw_extension.to_ascii_lowercase();
    if !is_supported_image(&extension) {
        return None;
    }
    let original_size = bytes.len() as u64;
    let mut decoded = image::load_from_memory(bytes).ok()?;
    let (width, height) = decoded.dimensions();
    if width > image.max_width && width > 0 {
        let new_height = (f64::from(height) * (f64::from(image.max_width) / f64::from(width)))
            .round()
            .max(1.0);
        decoded = decoded.resize_exact(image.max_width, new_height as u32, FilterType::Lanczos3);
    }
    let (out_extension, as_jpeg) = target_format(&extension, is_opaque(&decoded), image)?;
    let data = if as_jpeg {
        encode_jpeg(decoded, image.jpeg_quality)?
    } else {
        encode_png(decoded)?
    };
    let saved = original_size.checked_sub(data.len() as u64)?;
    Some(MediaOutcome {
        data,
        name: format!("{stem}.{out_extension}"),
        saved,
    })
}

/// The formats [`recompress`] reads, and the extension to write each as.
fn is_supported_image(extension: &str) -> bool {
    matches!(
        extension,
        "png" | "jpg" | "jpeg" | "bmp" | "gif" | "tiff" | "tif" | "webp"
    )
}

/// What a picture is written back as: its extension and whether it becomes a JPEG.
fn target_format(
    extension: &str,
    opaque: bool,
    image: ExcelImageOptions,
) -> Option<(&'static str, bool)> {
    let (out_extension, as_jpeg) = match extension {
        "jpg" | "tiff" | "tif" => ("jpg", true),
        "jpeg" => ("jpeg", true),
        "png" | "bmp" | "webp" => {
            if image.png_to_jpeg && opaque {
                ("jpg", true)
            } else {
                ("png", false)
            }
        }
        "gif" => ("png", false),
        _ => return None,
    };
    Some((out_extension, as_jpeg))
}

/// Whether every pixel is fully opaque, so the picture may lose its alpha channel.
fn is_opaque(image: &DynamicImage) -> bool {
    match image {
        DynamicImage::ImageRgb8(_) | DynamicImage::ImageLuma8(_) | DynamicImage::ImageRgb16(_) => {
            true
        }
        other => other.to_rgba8().pixels().all(|pixel| pixel[3] == 255),
    }
}

/// Encodes as JPEG at `quality`, transparency flattened on white.
fn encode_jpeg(image: DynamicImage, quality: u8) -> Option<Vec<u8>> {
    let rgb = flatten_on_white(image);
    let mut out = Vec::new();
    JpegEncoder::new_with_quality(&mut out, quality)
        .write_image(
            rgb.as_raw(),
            rgb.width(),
            rgb.height(),
            image::ExtendedColorType::Rgb8,
        )
        .ok()?;
    Some(out)
}

/// Encodes as PNG at the best compression the encoder offers.
fn encode_png(image: DynamicImage) -> Option<Vec<u8>> {
    let rgba = image.to_rgba8();
    let mut out = Vec::new();
    PngEncoder::new_with_quality(&mut out, CompressionType::Best, PngFilterType::Adaptive)
        .write_image(
            rgba.as_raw(),
            rgba.width(),
            rgba.height(),
            image::ExtendedColorType::Rgba8,
        )
        .ok()?;
    Some(out)
}

/// RGB with transparency composited on white, as JPEG has no alpha channel.
fn flatten_on_white(image: DynamicImage) -> RgbImage {
    let DynamicImage::ImageRgb8(rgb) = image else {
        let rgba = image.to_rgba8();
        let (width, height) = rgba.dimensions();
        let mut flattened = RgbImage::new(width, height);
        for (x, y, pixel) in rgba.enumerate_pixels() {
            let alpha = f32::from(pixel[3]) / 255.0;
            let mix =
                |channel: u8| (f32::from(channel) * alpha + 255.0 * (1.0 - alpha)).round() as u8;
            flattened.put_pixel(x, y, Rgb([mix(pixel[0]), mix(pixel[1]), mix(pixel[2])]));
        }
        return flattened;
    };
    rgb
}

/// Whether a part is one of the XML parts that media references live in.
fn is_xml_part(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, extension)| {
        extension.eq_ignore_ascii_case("xml") || extension.eq_ignore_ascii_case("rels")
    })
}

/// Drops media parts whose file name appears in no `.rels` or `.xml` part.
///
/// The check is a plain substring search, as in the tool this was ported from: it may keep a
/// picture that is only mentioned in text, which errs on the safe side.
fn remove_orphan_media(entries: &mut HashMap<String, Vec<u8>>) -> usize {
    let media: Vec<String> = entries
        .keys()
        .filter(|name| name.starts_with(MEDIA_PREFIX))
        .cloned()
        .collect();
    if media.is_empty() {
        return 0;
    }
    let mut references: Vec<String> = Vec::new();
    for (name, bytes) in entries.iter() {
        if name == CONTENT_TYPES || !is_xml_part(name) {
            continue;
        }
        if let Ok(text) = std::str::from_utf8(bytes) {
            references.push(text.to_owned());
        }
    }
    let mut removed = 0_usize;
    for key in media {
        let file_name = file_name_of(&key);
        if references.iter().any(|text| text.contains(file_name)) {
            continue;
        }
        entries.remove(&key);
        removed += 1;
    }
    removed
}

/// Rewrites every reference to a renamed media part.
fn update_xml_refs(entries: &mut HashMap<String, Vec<u8>>, old_name: &str, new_name: &str) {
    let keys: Vec<String> = entries
        .keys()
        .filter(|name| is_xml_part(name))
        .cloned()
        .collect();
    for key in keys {
        let Some(bytes) = entries.get(&key) else {
            continue;
        };
        let Ok(text) = String::from_utf8(bytes.clone()) else {
            continue;
        };
        if !text.contains(old_name) {
            continue;
        }
        entries.insert(key, text.replace(old_name, new_name).into_bytes());
    }
}

/// Makes `[Content_Types].xml` declare a picture's new extension.
///
/// The table maps extensions to content types, so a picture that turned from PNG into JPEG needs a
/// `jpg` entry. A picture still using the old extension keeps its entry, and the new one is added
/// next to it; otherwise the old entry is renamed.
fn update_content_types(
    entries: &mut HashMap<String, Vec<u8>>,
    old_extension: &str,
    new_extension: &str,
) {
    let (Some(old_type), Some(new_type)) = (
        content_type_for(old_extension),
        content_type_for(new_extension),
    ) else {
        return;
    };
    let Some(text) = entries
        .get(CONTENT_TYPES)
        .and_then(|bytes| std::str::from_utf8(bytes).ok())
        .map(str::to_owned)
    else {
        return;
    };
    let new_default = format!(r#"Extension="{new_extension}" ContentType="{new_type}""#);
    if old_extension == new_extension || old_type == new_type || text.contains(&new_default) {
        return;
    }
    let still_used = entries
        .keys()
        .any(|key| key.starts_with(MEDIA_PREFIX) && extension_of(key) == old_extension);
    let updated = if still_used {
        text.replace("</Types>", &format!("<Default {new_default}/></Types>"))
    } else {
        let old_default =
            format!(r#"<Default Extension="{old_extension}" ContentType="{old_type}"/>"#);
        if !text.contains(&old_default) {
            return;
        }
        text.replace(&old_default, &format!("<Default {new_default}/>"))
    };
    if updated != text {
        entries.insert(CONTENT_TYPES.to_owned(), updated.into_bytes());
    }
}

/// The part name with another file name in the same folder.
fn replace_file_name(key: &str, new_name: &str) -> String {
    match key.rsplit_once('/') {
        Some((dir, _)) => format!("{dir}/{new_name}"),
        None => new_name.to_owned(),
    }
}

/// The last segment of a part name.
fn file_name_of(key: &str) -> &str {
    key.rsplit('/').next().unwrap_or(key)
}

/// A file name's extension, lowercased.
fn extension_of(name: &str) -> String {
    name.rsplit_once('.')
        .map_or_else(String::new, |(_, extension)| extension.to_ascii_lowercase())
}

/// The content type the format gives an image extension.
fn content_type_for(extension: &str) -> Option<&'static str> {
    match extension {
        "jpg" | "jpeg" => Some("image/jpeg"),
        "png" => Some("image/png"),
        "gif" => Some("image/gif"),
        "bmp" => Some("image/bmp"),
        "tiff" | "tif" => Some("image/tiff"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Writing back: work file, negative optimisation, backup, replace
// ---------------------------------------------------------------------------

/// Distinguishes the work files of one process, so two runs never pick the same name.
static WORK_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// Writes `data` next to `path` and replaces `path` (the caller already knows it is smaller).
fn write_and_replace(
    data: &[u8],
    path: &Path,
    before: u64,
    candidate: u64,
    stats: ExcelCompressStats,
) -> Result<ExcelCompressSummary, ExcelCompressError> {
    let (mut file, work) = create_work_file(path)?;
    if let Err(source) = file.write_all(data).and_then(|()| file.flush()) {
        remove(&work);
        return Err(ExcelCompressError::Write { source });
    }
    drop(file);

    let backup = backup_path(path);
    if let Err(source) = fs::rename(path, &backup) {
        remove(&work);
        return Err(ExcelCompressError::Backup { source });
    }
    if let Err(source) = fs::rename(&work, path) {
        if fs::rename(&backup, path).is_err() {
            log::error!(
                "excel compress: {} stays as {} after a failed replace",
                path.display(),
                backup.display()
            );
        }
        remove(&work);
        return Err(ExcelCompressError::Replace { source });
    }
    Ok(ExcelCompressSummary {
        stats,
        before,
        after: candidate,
        backup: Some(backup),
        kept_original: false,
        cancelled: false,
    })
}

/// Removes a file, ignoring a failure: the caller is already on its way out.
fn remove(path: &Path) {
    if let Err(e) = fs::remove_file(path) {
        log::warn!("excel compress: could not remove {}: {e}", path.display());
    }
}

/// Creates a unique, hidden work file next to `path`, so the later renames stay on one volume.
///
/// One retry covers a name that another instance of Arke took in between; anything else (no
/// permission, read-only folder) is reported.
fn create_work_file(path: &Path) -> Result<(fs::File, PathBuf), ExcelCompressError> {
    let folder = path.parent().unwrap_or_else(|| Path::new("."));
    let name = path.file_name().map_or_else(
        || "workbook.xlsx".to_owned(),
        |name| name.to_string_lossy().into_owned(),
    );
    let pid = std::process::id();
    let mut last: Option<io::Error> = None;
    for _ in 0..2 {
        let sequence = WORK_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let candidate = folder.join(format!(".{name}.{pid}-{sequence}.xlsx.partial"));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => return Ok((file, candidate)),
            Err(source) => last = Some(source),
        }
    }
    Err(ExcelCompressError::Write {
        source: last.unwrap_or_else(|| io::Error::other("no work file could be created")),
    })
}

/// The zip path `path` may be backed up to: `name.xlsx.bak`, then `name.xlsx (2).bak`, ...
fn backup_path(path: &Path) -> PathBuf {
    let folder = path.parent().unwrap_or_else(|| Path::new("."));
    let name = path.file_name().map_or_else(
        || "workbook.xlsx".to_owned(),
        |name| name.to_string_lossy().into_owned(),
    );
    let candidate =
        unique_file_name(&name, "bak", |candidate| folder.join(candidate).exists());
    folder.join(candidate)
}

/// Writes every part back, in the order the package arrived in, at the strongest deflate level.
///
/// Returns `true` when `cancel` stopped it; the caller then drops the work file.
fn write_package<W: io::Write + io::Seek>(
    out: W,
    package: &Package,
    progress: &mut Progress<'_>,
) -> Result<bool, ExcelCompressError> {
    let mut zip = ZipWriter::new(out);
    let options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .compression_level(Some(9));
    let mut written: HashSet<&str> = HashSet::with_capacity(package.entries.len());
    for name in &package.order {
        let Some(data) = package.entry(name) else {
            continue;
        };
        if progress.is_cancelled() {
            return Ok(true);
        }
        zip.start_file(name.as_str(), options).map_err(zip_error)?;
        zip.write_all(data).map_err(write_error)?;
        written.insert(name.as_str());
        progress.written(data.len() as u64);
    }
    let mut extra: Vec<&String> = package
        .entries
        .keys()
        .filter(|name| !written.contains(name.as_str()))
        .collect();
    extra.sort();
    for name in extra {
        let Some(data) = package.entry(name) else {
            continue;
        };
        if progress.is_cancelled() {
            return Ok(true);
        }
        zip.start_file(name.as_str(), options).map_err(zip_error)?;
        zip.write_all(data).map_err(write_error)?;
        progress.written(data.len() as u64);
    }
    zip.finish().map_err(|e| ExcelCompressError::Write {
        source: io::Error::other(e),
    })?;
    Ok(false)
}

/// A zip write failure as the public error, keeping the zip error as the cause.
fn zip_error(error: zip::result::ZipError) -> ExcelCompressError {
    ExcelCompressError::Write {
        source: io::Error::other(error),
    }
}

/// An IO failure while writing the package.
const fn write_error(source: io::Error) -> ExcelCompressError {
    ExcelCompressError::Write { source }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt::Write as _;

    /// Packs borrowed parts into a deflated zip, mirroring `office::fixtures::package`.
    fn fixture_package(parts: &[(&str, &[u8])]) -> Vec<u8> {
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        let options = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .compression_level(Some(6));
        for (name, bytes) in parts {
            zip.start_file(*name, options).unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap().into_inner()
    }

    use image::{ImageFormat, RgbaImage};
    use tempfile::{TempDir, tempdir};

    const S: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
    const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
    const PKG: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
    const CT: &str = "http://schemas.openxmlformats.org/package/2006/content-types";
    const SHEET_TYPE: &str =
        "application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml";

    /// Progress that goes nowhere, for the tests that only look at the result.
    fn discard(_: ExcelProgress) {}

    /// Options with every rewrite off, for a test to switch on what it is about.
    fn options(cancel: &AtomicBool) -> ExcelOptions<'_> {
        ExcelOptions {
            cancel,
            progress: &discard,
            trim: ExcelTrim::None,
            optimize_types: false,
            keep_hidden: true,
            image: None,
        }
    }

    /// A zip with these parts stored (not deflated): the level-9 rewrite then always gets
    /// smaller, so a test that asserts on the new parts does not depend on the input's level.
    fn stored(parts: &[(&str, &[u8])]) -> Vec<u8> {
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        let settings = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        for (name, bytes) in parts {
            zip.start_file(*name, settings).unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap().into_inner()
    }

    /// A worksheet part: `before` goes ahead of `<sheetData>`, `after` behind it.
    fn sheet_xml(before: &str, data: &str, after: &str) -> String {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><worksheet xmlns="{S}" xmlns:r="{REL}">{before}<sheetData>{data}</sheetData>{after}</worksheet>"#
        )
    }

    /// The parts of a workbook with these sheets (name, `state` attribute, worksheet XML), shared
    /// strings, extra parts and extra `[Content_Types].xml` defaults (extension, content type).
    fn book_parts(
        sheets: &[(&str, Option<&str>, &str)],
        shared: &[&str],
        extra: &[(&str, &[u8])],
        defaults: &[(&str, &str)],
    ) -> Vec<(String, Vec<u8>)> {
        let mut workbook =
            format!(r#"<?xml version="1.0"?><workbook xmlns="{S}" xmlns:r="{REL}"><sheets>"#);
        let mut workbook_rels = String::new();
        let mut types = format!(r#"<?xml version="1.0"?><Types xmlns="{CT}">"#);
        types.push_str(r#"<Default Extension="xml" ContentType="application/xml"/>"#);
        for (extension, content_type) in defaults {
            write!(
                types,
                r#"<Default Extension="{extension}" ContentType="{content_type}"/>"#
            )
            .unwrap();
        }
        types.push_str(
            r#"<Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>"#,
        );
        types.push_str(
            r#"<Override PartName="/xl/sharedStrings.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sharedStrings+xml"/>"#,
        );
        let mut sheet_parts: Vec<(String, Vec<u8>)> = Vec::new();
        for (index, (name, state, data)) in sheets.iter().enumerate() {
            let number = index + 1;
            let state = state.map_or_else(String::new, |state| format!(r#" state="{state}""#));
            write!(
                workbook,
                r#"<sheet name="{name}" sheetId="{number}"{state} r:id="rId{number}"/>"#
            )
            .unwrap();
            write!(
                workbook_rels,
                r#"<Relationship Id="rId{number}" Type="{REL}/worksheet" Target="worksheets/sheet{number}.xml"/>"#
            )
            .unwrap();
            write!(
                types,
                r#"<Override PartName="/xl/worksheets/sheet{number}.xml" ContentType="{SHEET_TYPE}"/>"#
            )
            .unwrap();
            sheet_parts.push((
                format!("xl/worksheets/sheet{number}.xml"),
                data.as_bytes().to_vec(),
            ));
        }
        workbook.push_str("</sheets></workbook>");
        types.push_str("</Types>");
        let mut strings = format!(r#"<?xml version="1.0"?><sst xmlns="{S}">"#);
        for value in shared {
            write!(strings, "<si><t>{value}</t></si>").unwrap();
        }
        strings.push_str("</sst>");
        let workbook_rels = format!(
            r#"<?xml version="1.0"?><Relationships xmlns="{PKG}">{workbook_rels}</Relationships>"#
        );
        let root = format!(
            r#"<?xml version="1.0"?><Relationships xmlns="{PKG}"><Relationship Id="rId1" Type="{REL}/officeDocument" Target="xl/workbook.xml"/></Relationships>"#
        );
        let styles = format!(r#"<?xml version="1.0"?><styleSheet xmlns="{S}"/>"#);
        let mut all: Vec<(String, Vec<u8>)> = vec![
            ("_rels/.rels".to_owned(), root.into_bytes()),
            ("[Content_Types].xml".to_owned(), types.into_bytes()),
            ("xl/workbook.xml".to_owned(), workbook.into_bytes()),
            (
                "xl/_rels/workbook.xml.rels".to_owned(),
                workbook_rels.into_bytes(),
            ),
            ("xl/sharedStrings.xml".to_owned(), strings.into_bytes()),
            ("xl/styles.xml".to_owned(), styles.into_bytes()),
        ];
        all.extend(sheet_parts);
        all.extend(
            extra
                .iter()
                .map(|(name, bytes)| ((*name).to_owned(), (*bytes).to_vec())),
        );
        all
    }

    /// The same workbook, zipped with every part stored.
    fn book(
        sheets: &[(&str, Option<&str>, &str)],
        shared: &[&str],
        extra: &[(&str, &[u8])],
        defaults: &[(&str, &str)],
    ) -> Vec<u8> {
        let all = book_parts(sheets, shared, extra, defaults);
        let parts: Vec<(&str, &[u8])> = all
            .iter()
            .map(|(name, bytes)| (name.as_str(), bytes.as_slice()))
            .collect();
        stored(&parts)
    }

    /// The parts of a zip, by name.
    fn unzip(bytes: &[u8]) -> HashMap<String, Vec<u8>> {
        let mut archive = ZipArchive::new(Cursor::new(bytes)).unwrap();
        let mut out = HashMap::new();
        for index in 0..archive.len() {
            let mut entry = archive.by_index(index).unwrap();
            let name = entry.name().unwrap().into_owned();
            let mut buffer = Vec::new();
            entry.read_to_end(&mut buffer).unwrap();
            out.insert(name, buffer);
        }
        out
    }

    /// One part as text.
    fn text(parts: &HashMap<String, Vec<u8>>, name: &str) -> String {
        let bytes = parts
            .get(name)
            .unwrap_or_else(|| panic!("{name} is missing"));
        String::from_utf8(bytes.clone()).unwrap()
    }

    /// Whether quick-xml reads the whole part without an error.
    fn parses(bytes: &[u8]) -> bool {
        let mut reader = Reader::from_reader(Cursor::new(bytes));
        let mut buf = Vec::new();
        loop {
            match reader.read_event_into(&mut buf) {
                Ok(Event::Eof) => return true,
                Ok(_) => {}
                Err(_) => return false,
            }
            buf.clear();
        }
    }

    /// A workbook on disk, in a temporary folder.
    fn on_disk(package: &[u8]) -> (TempDir, PathBuf) {
        let dir = tempdir().unwrap();
        let path = dir.path().join("book.xlsx");
        fs::write(&path, package).unwrap();
        (dir, path)
    }

    /// Every `.partial` left in the folder.
    fn leftovers(dir: &Path) -> Vec<String> {
        fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".partial"))
            .collect()
    }

    /// The fixture the two trimming tests share: a gap in the middle, a trailing empty row and a
    /// merged range that spans both.
    fn sparse_sheet() -> (String, String) {
        let before = r#"<dimension ref="A1:D7"/><cols><col min="1" max="4" width="12"/></cols>"#;
        let data = r#"<row r="1"><c r="A1"><v>1</v></c><c r="C1"><v>3</v></c><c r="D1" t="inlineStr"><is><t/></is></c></row><row r="3"><c r="A3"><v>4</v></c></row><row r="7"><c r="A7" t="inlineStr"><is><t> </t></is></c></row>"#;
        let after = r#"<mergeCells count="2"><mergeCell ref="A1:C1"/><mergeCell ref="C1:D3"/></mergeCells>"#;
        (sheet_xml(before, data, after), data.to_owned())
    }

    #[test]
    fn a_tail_trim_drops_what_follows_the_data_and_keeps_the_gaps() {
        let (sheet, _) = sparse_sheet();
        let (dir, path) = on_disk(&book(&[("S1", None, &sheet)], &[], &[], &[]));
        let cancel = AtomicBool::new(false);
        let mut options = options(&cancel);
        options.trim = ExcelTrim::TailOnly;

        let summary = compress_in_place(&path, &options).unwrap();

        assert!(
            !summary.kept_original,
            "a stored package always deflates smaller"
        );
        assert_eq!(summary.stats.removed_rows, 4, "rows 4 to 7 are gone");
        assert_eq!(
            summary.stats.removed_cols, 1,
            "the empty cell in column D is gone"
        );
        let parts = unzip(&fs::read(&path).unwrap());
        let sheet = text(&parts, "xl/worksheets/sheet1.xml");
        assert!(sheet.contains(r#"<c r="A1">"#), "{sheet}");
        assert!(
            sheet.contains(r#"<c r="C1">"#),
            "a gap in the middle stays with TailOnly: {sheet}"
        );
        assert!(
            sheet.contains(r#"<c r="A3">"#),
            "row 3 keeps its number: {sheet}"
        );
        assert!(!sheet.contains("A7"), "the trailing row is gone: {sheet}");
        assert!(sheet.contains(r#"<dimension ref="A1:C3"/>"#), "{sheet}");
        assert!(
            sheet.contains(r#"<col min="1" max="3" width="12"/>"#),
            "{sheet}"
        );
        assert!(sheet.contains(r#"<mergeCell ref="A1:C1"/>"#), "{sheet}");
        assert!(sheet.contains(r#"<mergeCell ref="C1:C3"/>"#), "{sheet}");
        assert!(parses(sheet.as_bytes()));
        assert!(leftovers(dir.path()).is_empty());
    }

    #[test]
    fn an_empty_trim_also_drops_the_gaps_and_renumbers_every_reference() {
        let (sheet, _) = sparse_sheet();
        let (dir, path) = on_disk(&book(&[("S1", None, &sheet)], &[], &[], &[]));
        let cancel = AtomicBool::new(false);
        let mut options = options(&cancel);
        options.trim = ExcelTrim::AllEmpty;

        let summary = compress_in_place(&path, &options).unwrap();

        assert_eq!(summary.stats.removed_rows, 5);
        assert_eq!(summary.stats.removed_cols, 2);
        let parts = unzip(&fs::read(&path).unwrap());
        let sheet = text(&parts, "xl/worksheets/sheet1.xml");
        assert!(sheet.contains(r#"<c r="A1">"#), "{sheet}");
        assert!(
            sheet.contains(r#"<c r="B1">"#),
            "column C moved onto B: {sheet}"
        );
        assert!(
            sheet.contains(r#"<c r="A2">"#),
            "row 3 moved onto 2: {sheet}"
        );
        assert!(!sheet.contains(r#"r="C1""#), "{sheet}");
        assert!(!sheet.contains("A3"), "{sheet}");
        assert!(sheet.contains(r#"<dimension ref="A1:B2"/>"#), "{sheet}");
        assert!(
            sheet.contains(r#"<col min="1" max="2" width="12"/>"#),
            "{sheet}"
        );
        assert!(sheet.contains(r#"<mergeCells count="2">"#), "{sheet}");
        assert!(sheet.contains(r#"<mergeCell ref="A1:B1"/>"#), "{sheet}");
        assert!(sheet.contains(r#"<mergeCell ref="B1:B2"/>"#), "{sheet}");
        assert!(parses(sheet.as_bytes()));
        assert!(leftovers(dir.path()).is_empty());
    }

    #[test]
    fn text_that_reads_as_a_number_becomes_one_only_when_that_is_safe() {
        let data = r#"<row r="1"><c r="A1" t="s"><v>0</v></c></row><row r="2"><c r="A2" t="s"><v>1</v></c></row><row r="3"><c r="A3" t="s"><v>2</v></c></row><row r="4"><c r="A4" t="s"><v>3</v></c></row><row r="5"><c r="A5" t="s"><v>4</v></c></row>"#;
        let sheet = sheet_xml("", data, "");
        let shared = ["00123", "123456789012345678", "12.5", "-7", "1e3"];
        let (dir, path) = on_disk(&book(&[("S1", None, &sheet)], &shared, &[], &[]));
        let cancel = AtomicBool::new(false);
        let mut options = options(&cancel);
        options.optimize_types = true;

        let summary = compress_in_place(&path, &options).unwrap();

        assert_eq!(
            summary.stats.optimized_cells, 2,
            "only 12.5 and -7 are numbers"
        );
        let parts = unzip(&fs::read(&path).unwrap());
        let sheet = text(&parts, "xl/worksheets/sheet1.xml");
        assert!(
            sheet.contains(r#"<c r="A1" t="s">"#),
            "a code keeps its leading zero: {sheet}"
        );
        assert!(
            sheet.contains(r#"<c r="A2" t="s">"#),
            "18 digits would lose their last ones: {sheet}"
        );
        assert!(sheet.contains(r#"<c r="A3"><v>12.5</v></c>"#), "{sheet}");
        assert!(sheet.contains(r#"<c r="A4"><v>-7</v></c>"#), "{sheet}");
        assert!(
            sheet.contains(r#"<c r="A5" t="s">"#),
            "scientific notation stays text: {sheet}"
        );
        let strings = text(&parts, "xl/sharedStrings.xml");
        assert_eq!(strings.matches("<si>").count(), 3, "{strings}");
        assert!(parses(sheet.as_bytes()));
        assert!(leftovers(dir.path()).is_empty());
    }

    #[test]
    fn hidden_sheets_leave_every_part_when_they_are_dropped() {
        let sheet = sheet_xml("", r#"<row r="1"><c r="A1"><v>1</v></c></row>"#, "");
        let sheet_rels = format!(
            r#"<?xml version="1.0"?><Relationships xmlns="{PKG}"><Relationship Id="rId1" Type="{REL}/drawing" Target="../drawings/drawing1.xml"/></Relationships>"#
        );
        let package = book(
            &[
                ("Keep", None, &sheet),
                ("Hide", Some("hidden"), &sheet),
                ("Deep", Some("veryHidden"), &sheet),
            ],
            &[],
            &[("xl/worksheets/_rels/sheet2.xml.rels", sheet_rels.as_bytes())],
            &[],
        );
        let (dir, path) = on_disk(&package);
        let cancel = AtomicBool::new(false);
        let mut options = options(&cancel);
        options.keep_hidden = false;

        let summary = compress_in_place(&path, &options).unwrap();

        assert_eq!(summary.stats.removed_hidden_sheets, 2);
        assert_eq!(summary.stats.processed_sheets, 1);
        let parts = unzip(&fs::read(&path).unwrap());
        let workbook = text(&parts, "xl/workbook.xml");
        assert!(workbook.contains(r#"name="Keep""#), "{workbook}");
        assert!(!workbook.contains(r#"name="Hide""#), "{workbook}");
        assert!(!workbook.contains(r#"name="Deep""#), "{workbook}");
        let rels = text(&parts, "xl/_rels/workbook.xml.rels");
        assert!(rels.contains(r#"Id="rId1""#), "{rels}");
        assert!(!rels.contains(r#"Id="rId2""#), "{rels}");
        assert!(!rels.contains(r#"Id="rId3""#), "{rels}");
        let types = text(&parts, "[Content_Types].xml");
        assert!(types.contains("/xl/worksheets/sheet1.xml"), "{types}");
        assert!(!types.contains("/xl/worksheets/sheet2.xml"), "{types}");
        assert!(!types.contains("/xl/worksheets/sheet3.xml"), "{types}");
        assert!(parts.contains_key("xl/worksheets/sheet1.xml"));
        assert!(!parts.contains_key("xl/worksheets/sheet2.xml"));
        assert!(!parts.contains_key("xl/worksheets/sheet3.xml"));
        assert!(!parts.contains_key("xl/worksheets/_rels/sheet2.xml.rels"));
        assert!(parses(workbook.as_bytes()));
        assert!(leftovers(dir.path()).is_empty());
    }

    #[test]
    fn hidden_sheets_stay_when_asked_for_or_when_they_are_all_there_is() {
        let sheet = sheet_xml("", r#"<row r="1"><c r="A1"><v>1</v></c></row>"#, "");
        let both_hidden = book(
            &[
                ("Hide", Some("hidden"), &sheet),
                ("Deep", Some("veryHidden"), &sheet),
            ],
            &[],
            &[],
            &[],
        );
        let (dir, path) = on_disk(&both_hidden);
        let cancel = AtomicBool::new(false);
        let mut dropping = options(&cancel);
        dropping.keep_hidden = false;
        let summary = compress_in_place(&path, &dropping).unwrap();
        assert_eq!(
            summary.stats.removed_hidden_sheets, 0,
            "a workbook with nothing visible keeps its sheets"
        );
        let parts = unzip(&fs::read(&path).unwrap());
        assert!(text(&parts, "xl/workbook.xml").contains(r#"name="Deep""#));
        assert!(parts.contains_key("xl/worksheets/sheet2.xml"));
        assert!(leftovers(dir.path()).is_empty());

        let mixed = book(
            &[("Keep", None, &sheet), ("Hide", Some("hidden"), &sheet)],
            &[],
            &[],
            &[],
        );
        let (dir, path) = on_disk(&mixed);
        let summary = compress_in_place(&path, &options(&cancel)).unwrap();
        assert_eq!(
            summary.stats.removed_hidden_sheets, 0,
            "keep_hidden keeps them"
        );
        let parts = unzip(&fs::read(&path).unwrap());
        assert!(text(&parts, "xl/workbook.xml").contains(r#"name="Hide""#));
        assert!(parts.contains_key("xl/worksheets/sheet2.xml"));
        assert!(leftovers(dir.path()).is_empty());
    }

    #[test]
    fn the_thumbnail_and_the_calculation_chain_leave_with_their_relationships() {
        let sheet = sheet_xml("", r#"<row r="1"><c r="A1"><v>1</v></c></row>"#, "");
        let extra: [(&str, &[u8]); 2] = [
            ("docProps/thumbnail.jpeg", b"a thumbnail"),
            ("xl/calcChain.xml", br#"<?xml version="1.0"?><calcChain/>"#),
        ];
        let mut parts = book_parts(&[("S1", None, &sheet)], &[], &extra, &[]);
        for (name, bytes) in &mut parts {
            match name.as_str() {
                "_rels/.rels" => {
                    *bytes = format!(
                        r#"<?xml version="1.0"?><Relationships xmlns="{PKG}"><Relationship Id="rId1" Type="{REL}/officeDocument" Target="xl/workbook.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/package/2006/relationships/metadata/thumbnail" Target="docProps/thumbnail.jpeg"/></Relationships>"#
                    )
                    .into_bytes();
                }
                "xl/_rels/workbook.xml.rels" => {
                    *bytes = format!(
                        r#"<?xml version="1.0"?><Relationships xmlns="{PKG}"><Relationship Id="rId1" Type="{REL}/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="{REL}/calcChain" Target="calcChain.xml"/></Relationships>"#
                    )
                    .into_bytes();
                }
                "[Content_Types].xml" => {
                    let types = String::from_utf8(bytes.clone()).unwrap_or_default();
                    *bytes = types
                        .replace(
                            "</Types>",
                            r#"<Override PartName="/docProps/thumbnail.jpeg" ContentType="image/jpeg"/><Override PartName="/xl/calcChain.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.calcChain+xml"/></Types>"#,
                        )
                        .into_bytes();
                }
                _ => {}
            }
        }
        let borrowed: Vec<(&str, &[u8])> = parts
            .iter()
            .map(|(name, bytes)| (name.as_str(), bytes.as_slice()))
            .collect();
        let (dir, path) = on_disk(&stored(&borrowed));
        let cancel = AtomicBool::new(false);

        let summary = compress_in_place(&path, &options(&cancel)).unwrap();

        assert!(
            !summary.kept_original,
            "the stored package deflates smaller"
        );
        let parts = unzip(&fs::read(&path).unwrap());
        assert!(!parts.contains_key("docProps/thumbnail.jpeg"));
        assert!(!parts.contains_key("xl/calcChain.xml"));
        let root = text(&parts, "_rels/.rels");
        assert!(!root.contains("thumbnail"), "{root}");
        assert!(root.contains("xl/workbook.xml"), "{root}");
        let rels = text(&parts, "xl/_rels/workbook.xml.rels");
        assert!(!rels.contains("calcChain"), "{rels}");
        let types = text(&parts, "[Content_Types].xml");
        assert!(!types.contains("/docProps/thumbnail.jpeg"), "{types}");
        assert!(!types.contains("/xl/calcChain.xml"), "{types}");
        assert!(parses(root.as_bytes()));
        assert!(parses(rels.as_bytes()));
        assert!(leftovers(dir.path()).is_empty());
    }

    #[test]
    fn unused_shared_strings_are_dropped_and_every_index_follows() {
        let first = sheet_xml(
            "",
            r#"<row r="1"><c r="A1" t="s"><v>0</v></c></row><row r="2"><c r="A2" t="s"><v>3</v></c></row>"#,
            "",
        );
        let second = sheet_xml("", r#"<row r="1"><c r="A1" t="s"><v>1</v></c></row>"#, "");
        let package = book(
            &[("One", None, &first), ("Two", None, &second)],
            &["a", "b", "unused", "c"],
            &[],
            &[],
        );
        let (dir, path) = on_disk(&package);
        let cancel = AtomicBool::new(false);

        let summary = compress_in_place(&path, &options(&cancel)).unwrap();

        assert_eq!(summary.stats.removed_shared_strings, 1);
        let parts = unzip(&fs::read(&path).unwrap());
        let strings = text(&parts, "xl/sharedStrings.xml");
        assert!(!strings.contains("unused"), "{strings}");
        assert_eq!(strings.matches("<si>").count(), 3, "{strings}");
        let first = text(&parts, "xl/worksheets/sheet1.xml");
        assert!(first.contains(r#"<c r="A1" t="s"><v>0</v></c>"#), "{first}");
        assert!(
            first.contains(r#"<c r="A2" t="s"><v>2</v></c>"#),
            "index 3 is now 2: {first}"
        );
        let second = text(&parts, "xl/worksheets/sheet2.xml");
        assert!(
            second.contains(r#"<c r="A1" t="s"><v>1</v></c>"#),
            "{second}"
        );
        assert!(parses(first.as_bytes()));
        assert!(leftovers(dir.path()).is_empty());
    }

    /// `len` bytes from a fixed pseudo-random sequence (splitmix64): deflate cannot shrink them.
    fn noise(len: usize) -> Vec<u8> {
        let mut state = 0x2545_F491_4F6C_DD1D_u64;
        (0..len)
            .map(|_| {
                state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
                let mut mixed = state;
                mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
                mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
                (mixed ^ (mixed >> 31)) as u8
            })
            .collect()
    }

    /// An opaque noise PNG, the kind a screenshot's picture is: it shrinks a lot when scaled.
    fn noise_png(size: u32) -> Vec<u8> {
        let mut pixels = noise((size * size * 4) as usize);
        for pixel in pixels.as_chunks_mut::<4>().0 {
            pixel[3] = 255;
        }
        let image = RgbaImage::from_raw(size, size, pixels).unwrap();
        let mut out = Cursor::new(Vec::new());
        image.write_to(&mut out, ImageFormat::Png).unwrap();
        out.into_inner()
    }

    /// A JPEG saved at quality 10: re-encoding it at 85 always makes it bigger.
    fn rough_jpeg(size: u32) -> Vec<u8> {
        let mut pixels = noise((size * size * 3) as usize);
        for pixel in pixels.iter_mut().step_by(3) {
            // Keep the noise away from the very edges, so the decoder and encoder agree.
            *pixel = pixel.saturating_add(1);
        }
        let image = image::RgbImage::from_raw(size, size, pixels).unwrap();
        let mut out = Vec::new();
        JpegEncoder::new_with_quality(&mut out, 10)
            .encode_image(&image)
            .unwrap();
        out
    }

    /// The parts of a workbook that carries one picture, a drawing and the drawing's rels.
    fn picture_parts(name: &str, picture: &[u8]) -> Vec<(String, Vec<u8>)> {
        let drawing = format!(
            r#"<?xml version="1.0"?><xdr:wsDr xmlns:xdr="http://schemas.openxmlformats.org/drawingml/2006/spreadsheetDrawing" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="{REL}"><xdr:oneCellAnchor><xdr:pic><xdr:blipFill><a:blip r:embed="rId1"/></xdr:blipFill></xdr:pic></xdr:oneCellAnchor></xdr:wsDr>"#
        );
        let drawing_rels = format!(
            r#"<?xml version="1.0"?><Relationships xmlns="{PKG}"><Relationship Id="rId1" Type="{REL}/image" Target="../media/{name}"/></Relationships>"#
        );
        vec![
            (format!("xl/media/{name}"), picture.to_vec()),
            ("xl/drawings/drawing1.xml".to_owned(), drawing.into_bytes()),
            (
                "xl/drawings/_rels/drawing1.xml.rels".to_owned(),
                drawing_rels.into_bytes(),
            ),
        ]
    }

    /// A workbook with one sheet and one picture in it.
    ///
    /// Built with the shared fixture helper, whose parts are deflated: every test using this one
    /// makes the picture much smaller, so the rewrite is smaller whatever the deflate level.
    fn picture_book(name: &str, picture: &[u8]) -> Vec<u8> {
        let sheet = sheet_xml("", r#"<row r="1"><c r="A1"><v>1</v></c></row>"#, "");
        let extra = picture_parts(name, picture);
        let borrowed: Vec<(&str, &[u8])> = extra
            .iter()
            .map(|(name, bytes)| (name.as_str(), bytes.as_slice()))
            .collect();
        let with_picture = book_parts(
            &[("S1", None, &sheet)],
            &[],
            &borrowed,
            &[("png", "image/png")],
        );
        let parts: Vec<(&str, &[u8])> = with_picture
            .iter()
            .map(|(name, bytes)| (name.as_str(), bytes.as_slice()))
            .collect();
        fixture_package(&parts)
    }

    #[test]
    fn pictures_are_scaled_down_and_re_encoded() {
        let picture = noise_png(64);
        let (dir, path) = on_disk(&picture_book("image1.png", &picture));
        let cancel = AtomicBool::new(false);
        let mut options = options(&cancel);
        options.image = Some(ExcelImageOptions {
            max_width: 16,
            jpeg_quality: 85,
            png_to_jpeg: false,
        });

        let summary = compress_in_place(&path, &options).unwrap();

        assert_eq!(summary.stats.compressed_images, 1);
        assert!(summary.stats.image_saved_bytes > 0);
        let parts = unzip(&fs::read(&path).unwrap());
        let shrunk = parts.get("xl/media/image1.png").unwrap();
        assert!(
            shrunk.len() < picture.len(),
            "{} vs {}",
            shrunk.len(),
            picture.len()
        );
        let decoded = image::load_from_memory(shrunk).unwrap();
        assert_eq!(decoded.dimensions(), (16, 16));
        let rels = text(&parts, "xl/drawings/_rels/drawing1.xml.rels");
        assert!(rels.contains("../media/image1.png"), "{rels}");
        let types = text(&parts, "[Content_Types].xml");
        assert!(
            types.contains(r#"Extension="png" ContentType="image/png""#),
            "{types}"
        );
        assert!(leftovers(dir.path()).is_empty());
    }

    #[test]
    fn a_picture_that_cannot_get_smaller_keeps_its_bytes() {
        let picture = rough_jpeg(32);
        let (dir, path) = on_disk(&picture_book("image1.jpg", &picture));
        let cancel = AtomicBool::new(false);
        let mut options = options(&cancel);
        options.image = Some(ExcelImageOptions {
            max_width: 64,
            jpeg_quality: 85,
            png_to_jpeg: false,
        });

        let summary = compress_in_place(&path, &options).unwrap();

        assert_eq!(summary.stats.compressed_images, 0, "85 is bigger than 10");
        assert_eq!(summary.stats.image_saved_bytes, 0);
        let parts = unzip(&fs::read(&path).unwrap());
        assert_eq!(parts.get("xl/media/image1.jpg").unwrap(), &picture);
        assert!(leftovers(dir.path()).is_empty());
    }

    #[test]
    fn an_opaque_picture_can_turn_into_a_jpeg() {
        let picture = noise_png(32);
        let (dir, path) = on_disk(&picture_book("image1.png", &picture));
        let cancel = AtomicBool::new(false);
        let mut options = options(&cancel);
        options.image = Some(ExcelImageOptions {
            max_width: 16,
            jpeg_quality: 72,
            png_to_jpeg: true,
        });

        let summary = compress_in_place(&path, &options).unwrap();

        assert_eq!(summary.stats.compressed_images, 1);
        let parts = unzip(&fs::read(&path).unwrap());
        assert!(!parts.contains_key("xl/media/image1.png"));
        let jpeg = parts.get("xl/media/image1.jpg").unwrap();
        assert_eq!(
            image::load_from_memory(jpeg).unwrap().dimensions(),
            (16, 16)
        );
        let rels = text(&parts, "xl/drawings/_rels/drawing1.xml.rels");
        assert!(rels.contains("../media/image1.jpg"), "{rels}");
        let types = text(&parts, "[Content_Types].xml");
        assert!(
            types.contains(r#"Extension="jpg" ContentType="image/jpeg""#),
            "{types}"
        );
        assert!(!types.contains(r#"Extension="png""#), "{types}");
        assert!(leftovers(dir.path()).is_empty());
    }

    #[test]
    fn a_bigger_rewrite_leaves_the_file_alone() {
        let sheet = sheet_xml("", r#"<row r="1"><c r="A1"><v>1</v></c></row>"#, "");
        // The XML is deflated like in a real workbook and the noise is stored: writing the package
        // back only adds deflate's overhead on the noise, so the result is bigger.
        let mut all = book_parts(&[("S1", None, &sheet)], &[], &[], &[]);
        all.push(("xl/random.bin".to_owned(), noise(4 * 1024 * 1024)));
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        let deflated = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        let raw = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        for (name, bytes) in &all {
            let settings = if name.ends_with("random.bin") {
                raw
            } else {
                deflated
            };
            zip.start_file(name.as_str(), settings).unwrap();
            zip.write_all(bytes).unwrap();
        }
        let package = zip.finish().unwrap().into_inner();
        let (dir, path) = on_disk(&package);
        let before = fs::read(&path).unwrap();
        let cancel = AtomicBool::new(false);

        let summary = compress_in_place(&path, &options(&cancel)).unwrap();

        assert!(
            summary.kept_original,
            "deflating noise only adds overhead: {} -> {}",
            summary.before, summary.after
        );
        assert!(!summary.cancelled);
        assert_eq!(summary.before, before.len() as u64);
        assert_eq!(summary.after, summary.before);
        assert!(summary.backup.is_none());
        assert_eq!(fs::read(&path).unwrap(), before, "the file did not move");
        let names: Vec<String> = fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["book.xlsx".to_owned()], "no .bak, no .partial");
    }

    /// A workbook small enough to rewrite quickly: one sheet with one cell.
    fn tiny_book() -> Vec<u8> {
        let sheet = sheet_xml("", r#"<row r="1"><c r="A1"><v>1</v></c></row>"#, "");
        book(&[("S1", None, &sheet)], &[], &[], &[])
    }

    #[test]
    fn a_successful_run_leaves_the_original_as_the_backup() {
        let original = tiny_book();
        let (dir, path) = on_disk(&original);
        let cancel = AtomicBool::new(false);

        let mut summary = compress_in_place(&path, &options(&cancel)).unwrap();

        assert!(!summary.kept_original);
        assert!(!summary.cancelled);
        assert_eq!(summary.stats.processed_sheets, 1);
        let backup = summary.backup.take().expect("a replaced file has a backup");
        assert_eq!(backup, dir.path().join("book.xlsx.bak"));
        assert_eq!(
            fs::read(&backup).unwrap(),
            original,
            "the backup is the original"
        );
        let replaced = fs::read(&path).unwrap();
        assert_eq!(summary.after, replaced.len() as u64);
        assert!(summary.after < summary.before);
        assert_eq!(unzip(&replaced).len(), unzip(&original).len());
        assert!(leftovers(dir.path()).is_empty());
    }

    #[test]
    fn an_existing_backup_is_numbered_not_replaced() {
        let original = tiny_book();
        let (dir, path) = on_disk(&original);
        let older = dir.path().join("book.xlsx.bak");
        fs::write(&older, b"older backup").unwrap();
        let cancel = AtomicBool::new(false);

        let mut summary = compress_in_place(&path, &options(&cancel)).unwrap();

        let backup = summary.backup.take().expect("a backup is made");
        assert_eq!(backup, dir.path().join("book.xlsx (2).bak"));
        assert_eq!(fs::read(&backup).unwrap(), original);
        assert_eq!(fs::read(&older).unwrap(), b"older backup");
        assert!(leftovers(dir.path()).is_empty());
    }

    #[test]
    fn cancelling_leaves_the_file_and_the_folder_alone() {
        let original = tiny_book();
        let (dir, path) = on_disk(&original);
        let cancel = AtomicBool::new(true);

        let summary = compress_in_place(&path, &options(&cancel)).unwrap();

        assert!(summary.cancelled);
        assert!(!summary.kept_original);
        assert!(summary.backup.is_none());
        assert_eq!(summary.after, summary.before);
        assert_eq!(fs::read(&path).unwrap(), original);
        let names: Vec<String> = fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["book.xlsx".to_owned()]);
    }

    #[test]
    fn an_encrypted_workbook_is_refused_before_anything_is_touched() {
        let (dir, path) = on_disk(b"");
        let mut encrypted = OLE_MAGIC.to_vec();
        encrypted.resize(2048, 0);
        fs::write(&path, &encrypted).unwrap();
        let cancel = AtomicBool::new(false);

        let error = compress_in_place(&path, &options(&cancel)).unwrap_err();

        assert!(matches!(error, ExcelCompressError::Encrypted), "{error}");
        // The wording is localized and the suite changes the global locale, so only the fact
        // that the error reads as a message is asserted here.
        assert!(!error.to_string().is_empty());
        assert_eq!(fs::read(&path).unwrap(), encrypted);
        assert!(leftovers(dir.path()).is_empty());
    }

    #[test]
    fn a_file_that_is_not_a_zip_is_refused() {
        let (dir, path) = on_disk(b"this is not a workbook");
        let cancel = AtomicBool::new(false);

        let error = compress_in_place(&path, &options(&cancel)).unwrap_err();

        assert!(matches!(error, ExcelCompressError::NotZip), "{error}");
        assert_eq!(fs::read(&path).unwrap(), b"this is not a workbook");
        assert!(leftovers(dir.path()).is_empty());
    }

    #[test]
    fn a_workbook_over_the_limit_is_refused() {
        let error = check_size(MAX_XLSX_BYTES + 1).unwrap_err();
        assert!(
            matches!(error, ExcelCompressError::TooLarge { .. }),
            "{error}"
        );
        assert!(check_size(MAX_XLSX_BYTES).is_ok());
        assert!(check_size(0).is_ok());
    }

    #[test]
    fn only_a_workbook_extension_is_accepted() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("report.xls");
        let cancel = AtomicBool::new(false);

        let error = compress_in_place(&path, &options(&cancel)).unwrap_err();

        assert!(
            matches!(error, ExcelCompressError::NotXlsx { .. }),
            "{error}"
        );
        assert!(has_xlsx_extension(Path::new("Book.XLSX")));
        assert!(has_xlsx_extension(Path::new("a.xlsx")));
        assert!(!has_xlsx_extension(Path::new("a.xlsm")));
        assert!(!has_xlsx_extension(Path::new("a.xlsx.tmp")));
    }
}
