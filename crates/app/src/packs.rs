//! Capability packs: the video and PDF engines' runtimes, downloaded on first use.
//!
//! The payloads used to be embedded in `arke.exe` (36.8 MB for VLC, 3.9 MB for PDFium). A release
//! build now carries only a catalog: each pack's version, architecture, URL, archive hash and the
//! exact file inventory its runtime must have. [`load`] fetches the archive into
//! `%LOCALAPPDATA%\Xarke\packs`, resumes an interrupted download, verifies the archive against the
//! catalog before anything is unpacked, and hands the bytes to the runtime module
//! (`vlc_runtime` / `pdf_runtime`) that validates and publishes the tree.
//!
//! The archive hash is compiled into the executable: Cloudflare R2 (or any other host) is only a
//! dumb store, and a tampered or mixed-up object can never become a loaded DLL. A file picked by
//! the user ("import offline pack") goes through the same check.

use std::io::{Read as _, Seek as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

/// One pack a release build knows how to install.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PackId {
    Vlc,
    Pdfium,
}

impl PackId {
    /// The catalog id and the folder name under the R2 prefix.
    pub(crate) const fn key(self) -> &'static str {
        match self {
            Self::Vlc => "vlc",
            Self::Pdfium => "pdfium",
        }
    }

    pub(crate) fn entry(self) -> Option<&'static CatalogEntry> {
        catalog()?.packs.iter().find(|pack| pack.id == self.key())
    }

    /// Slot in [`INSTALLED`].
    const fn index(self) -> usize {
        match self {
            Self::Vlc => 0,
            Self::Pdfium => 1,
        }
    }

    fn progress(self) -> &'static PackProgress {
        match self {
            Self::Vlc => &VLC_PROGRESS,
            Self::Pdfium => &PDFIUM_PROGRESS,
        }
    }
}

/// One file of a pack's runtime, as the catalog and the pack's own manifest describe it.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct PackFile {
    pub(crate) path: String,
    pub(crate) size: u64,
    pub(crate) sha256: String,
}

/// The identity part of a pack manifest: what the runtime's cache directory is derived from.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct PackManifest {
    pub(crate) version: String,
    pub(crate) arch: String,
    #[serde(default)]
    pub(crate) source: String,
    pub(crate) files: Vec<PackFile>,
}

/// One catalog row. `files` is the VLC file inventory (its cache identity); PDFium is one DLL and
/// carries `dll_sha256` instead.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct CatalogEntry {
    pub(crate) id: String,
    /// The pinned engine version, as the runtime reports it.
    pub(crate) version: String,
    /// URL-safe directory name (`3.0.24`, `160.0.8193.0`).
    pub(crate) slot: String,
    pub(crate) arch: String,
    pub(crate) url: String,
    pub(crate) archive_sha256: String,
    pub(crate) archive_len: u64,
    pub(crate) unpacked_len: u64,
    pub(crate) file_count: usize,
    #[serde(default)]
    pub(crate) files: Vec<PackFile>,
    #[serde(default)]
    pub(crate) dll_sha256: String,
    #[serde(default)]
    pub(crate) source: String,
}

impl CatalogEntry {
    /// The manifest the runtime validates its published tree against.
    pub(crate) fn manifest(&self) -> PackManifest {
        PackManifest {
            version: self.version.clone(),
            arch: self.arch.clone(),
            source: self.source.clone(),
            files: self.files.clone(),
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
struct Catalog {
    #[allow(
        dead_code,
        reason = "the schema number is read to reject unknown future catalogs"
    )]
    schema: u32,
    packs: Vec<CatalogEntry>,
}

#[cfg(arke_pack_catalog)]
const CATALOG_TEXT: &str = include_str!(env!("ARKE_PACKS_CATALOG"));
#[cfg(not(arke_pack_catalog))]
const CATALOG_TEXT: &str = "";

fn catalog() -> Option<&'static Catalog> {
    static PARSED: OnceLock<Option<Catalog>> = OnceLock::new();
    PARSED
        .get_or_init(|| {
            if CATALOG_TEXT.trim().is_empty() {
                return None;
            }
            match serde_json::from_str::<Catalog>(CATALOG_TEXT) {
                Ok(catalog) if catalog.schema == 1 => Some(catalog),
                Ok(catalog) => {
                    log::warn!(
                        "capability catalog schema {} is not supported",
                        catalog.schema
                    );
                    None
                }
                Err(error) => {
                    log::warn!("capability catalog is malformed: {error}");
                    None
                }
            }
        })
        .as_ref()
}

/// The packs this build expects, for the settings page.
pub(crate) fn known() -> Vec<&'static CatalogEntry> {
    catalog()
        .map(|c| c.packs.iter().collect())
        .unwrap_or_default()
}

/// Live download progress of one pack, shared by every window of this process.
pub(crate) struct PackProgress {
    active: AtomicBool,
    done: AtomicU64,
    total: AtomicU64,
    cancel: AtomicBool,
}

impl PackProgress {
    const fn new() -> Self {
        Self {
            active: AtomicBool::new(false),
            done: AtomicU64::new(0),
            total: AtomicU64::new(0),
            cancel: AtomicBool::new(false),
        }
    }

    /// `(done, total)` while this pack is being downloaded; `None` otherwise.
    pub(crate) fn snapshot(&self) -> Option<(u64, u64)> {
        self.active.load(Ordering::Relaxed).then(|| {
            (
                self.done.load(Ordering::Relaxed),
                self.total.load(Ordering::Relaxed),
            )
        })
    }

    /// Stops the download at its next chunk; the partial file is kept for resuming.
    pub(crate) fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

static VLC_PROGRESS: PackProgress = PackProgress::new();
static PDFIUM_PROGRESS: PackProgress = PackProgress::new();

/// One download per pack at a time: a settings download and a preview download can start
/// together, and two writers must never share the `.part` file.
static VLC_LOAD: Mutex<()> = Mutex::new(());
static PDFIUM_LOAD: Mutex<()> = Mutex::new(());

impl PackId {
    fn load_lock(self) -> MutexGuard<'static, ()> {
        match self {
            Self::Vlc => VLC_LOAD.lock().unwrap_or_else(|error| error.into_inner()),
            Self::Pdfium => PDFIUM_LOAD
                .lock()
                .unwrap_or_else(|error| error.into_inner()),
        }
    }
}

/// `(done, total)` while `id` downloads, for the preview card and the settings row.
pub(crate) fn snapshot(id: PackId) -> Option<(u64, u64)> {
    id.progress().snapshot()
}

/// Asks the running download of `id` to stop.
pub(crate) fn cancel(id: PackId) {
    id.progress().cancel();
}

#[derive(Debug)]
pub(crate) enum PackError {
    /// This build knows no such pack (a development build without a catalog).
    Unknown,
    /// Arke is replacing its own executable; nothing may download or publish right now.
    Updating,
    /// No network, TLS or proxy failure.
    Network(String),
    /// The server answered with a status other than 200/206.
    Status(u32),
    /// The user cancelled.
    Cancelled,
    /// The downloaded or imported bytes are not the catalog's archive.
    Hash,
    /// The archive is longer or shorter than the catalog says.
    Length {
        expected: u64,
        actual: u64,
    },
    Io(String),
}

impl std::fmt::Display for PackError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unknown => write!(
                f,
                "this build has no engine catalog; reinstall {} from an official build",
                crate::brand::NAME
            ),
            Self::Updating => write!(
                f,
                "{} is updating; try again after the restart",
                crate::brand::NAME
            ),
            Self::Network(reason) => write!(f, "the engine can't be downloaded ({reason})"),
            Self::Status(status) => write!(f, "the engine download failed (HTTP {status})"),
            Self::Cancelled => write!(f, "the engine download was cancelled"),
            Self::Hash => write!(f, "the engine download is damaged; try again"),
            Self::Length { expected, actual } => write!(
                f,
                "the engine download is incomplete ({actual} of {expected} bytes)"
            ),
            Self::Io(reason) => write!(f, "the engine can't be stored ({reason})"),
        }
    }
}

impl From<std::io::Error> for PackError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error.to_string())
    }
}

/// The downloaded archive for `id`, verified against the catalog. Downloads when this machine
/// does not have it yet; safe to call from a background thread (never the UI thread).
pub(crate) fn load(id: PackId) -> Result<Vec<u8>, PackError> {
    let entry = id.entry().ok_or(PackError::Unknown)?;
    if crate::update::is_replacing() {
        return Err(PackError::Updating);
    }
    let archive = archive_path(entry)?;
    if let Ok(bytes) = read_verified(&archive, entry) {
        return Ok(bytes);
    }

    // Waiting here lets the other caller finish; its archive is verified again below.
    let _guard = id.load_lock();
    if let Ok(bytes) = read_verified(&archive, entry) {
        return Ok(bytes);
    }
    let _ = std::fs::remove_file(&archive);

    let bytes = download(entry)?;
    verify_bytes(&bytes, entry)?;
    write_archive(&archive, &bytes)?;
    Ok(bytes)
}

/// Installs an archive the user picked (an offline pack): same catalog check, then the normal
/// first-use path publishes it.
pub(crate) fn import_file(id: PackId, source: &Path) -> Result<(), PackError> {
    let entry = id.entry().ok_or(PackError::Unknown)?;
    let mut file = std::fs::File::open(source)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    verify_bytes(&bytes, entry)?;
    write_archive(&archive_path(entry)?, &bytes)
}

/// Answers from [`installed`], `None` until checked. Verifying a runtime hashes its whole tree
/// (tens of MB for VLC), so drawing reads [`installed_cached`] and the slow check runs on a
/// background thread.
static INSTALLED: Mutex<[Option<bool>; 2]> = Mutex::new([None, None]);

fn installed_slot() -> MutexGuard<'static, [Option<bool>; 2]> {
    INSTALLED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Whether the runtime tree (not just the archive) is unpacked and verified. Hashes the runtime
/// the first time, so call it from a background thread; later calls read the cached answer.
pub(crate) fn installed(id: PackId) -> bool {
    if let Some(known) = installed_cached(id) {
        return known;
    }
    let installed = match id {
        PackId::Vlc => crate::vlc_runtime::installed(),
        PackId::Pdfium => crate::pdf_runtime::installed(),
    };
    installed_slot()[id.index()] = Some(installed);
    installed
}

/// The last [`installed`] answer, without touching the disk; `None` until checked. What drawing
/// uses.
pub(crate) fn installed_cached(id: PackId) -> Option<bool> {
    installed_slot()[id.index()]
}

/// The runtime was just published and verified by `prepare`: remember it as installed, without
/// hashing the tree again.
pub(crate) fn note_installed(id: PackId) {
    installed_slot()[id.index()] = Some(true);
}

#[cfg(test)]
pub(crate) fn reset_installed_cache() {
    *installed_slot() = [None, None];
}

/// Removes the downloaded archive once its runtime tree is published: the unpacked tree is what
/// playback uses, and holding both would double the disk cost.
pub(crate) fn forget_archive(id: PackId) {
    if let Some(entry) = id.entry()
        && let Ok(path) = archive_path(entry)
    {
        let _ = std::fs::remove_file(path);
    }
}

fn pack_dir() -> Result<PathBuf, PackError> {
    let dir = crate::paths::local_dir()
        .ok_or_else(|| PackError::Io("no local application data folder".into()))?
        .join("packs");
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn archive_path(entry: &CatalogEntry) -> Result<PathBuf, PackError> {
    let short = entry
        .archive_sha256
        .get(..16)
        .unwrap_or(&entry.archive_sha256);
    Ok(pack_dir()?.join(format!(
        "{}-{}-{}-{short}.zip",
        entry.id, entry.slot, entry.arch
    )))
}

fn read_verified(path: &Path, entry: &CatalogEntry) -> Result<Vec<u8>, PackError> {
    let mut file = std::fs::File::open(path)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    verify_bytes(&bytes, entry)?;
    Ok(bytes)
}

fn write_archive(path: &Path, bytes: &[u8]) -> Result<(), PackError> {
    let part = path.with_extension("import");
    {
        let mut file = std::fs::File::create(&part)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    let _ = std::fs::remove_file(path);
    std::fs::rename(&part, path)?;
    Ok(())
}

fn download(entry: &CatalogEntry) -> Result<Vec<u8>, PackError> {
    let progress = match entry.id.as_str() {
        "vlc" => PackId::Vlc.progress(),
        _ => PackId::Pdfium.progress(),
    };
    progress.done.store(0, Ordering::Relaxed);
    progress.total.store(entry.archive_len, Ordering::Relaxed);
    progress.cancel.store(false, Ordering::Relaxed);
    progress.active.store(true, Ordering::Relaxed);
    let result = download_inner(entry, progress);
    progress.active.store(false, Ordering::Relaxed);
    result
}

fn download_inner(entry: &CatalogEntry, progress: &PackProgress) -> Result<Vec<u8>, PackError> {
    let dir = pack_dir()?;
    let part = dir.join(format!("{}-{}-{}.part", entry.id, entry.slot, entry.arch));
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&part)?;
    let mut cancelled = false;
    let outcome = crate::win_http::get_resumed_via(
        &entry.url,
        &mut file,
        &mut |done, total| {
            progress.done.store(done, Ordering::Relaxed);
            if let Some(total) = total {
                progress.total.store(total, Ordering::Relaxed);
            }
            if progress.cancel.load(Ordering::Relaxed) {
                cancelled = true;
                return false;
            }
            true
        },
        None,
    );
    if cancelled {
        return Err(PackError::Cancelled);
    }
    match outcome {
        Ok(()) => {}
        Err(crate::win_http::HttpError::Status(status)) => {
            let _ = std::fs::remove_file(&part);
            return Err(PackError::Status(status));
        }
        Err(crate::win_http::HttpError::Stopped) => {
            let _ = std::fs::remove_file(&part);
            return Err(PackError::Cancelled);
        }
        Err(error) => {
            // A network failure keeps the partial file: the next attempt resumes it.
            return Err(PackError::Network(error.to_string()));
        }
    }
    let mut bytes = Vec::new();
    file.rewind()?;
    file.read_to_end(&mut bytes)?;
    drop(file);
    if let Err(error) = verify_bytes(&bytes, entry) {
        let _ = std::fs::remove_file(&part);
        return Err(error);
    }
    // The verified bytes are written to the archive path next; a kept `.part` would only
    // double the disk used by the download.
    let _ = std::fs::remove_file(&part);
    Ok(bytes)
}

fn verify_bytes(bytes: &[u8], entry: &CatalogEntry) -> Result<(), PackError> {
    let actual = bytes.len() as u64;
    if actual != entry.archive_len {
        return Err(PackError::Length {
            expected: entry.archive_len,
            actual,
        });
    }
    let digest = format!("{:x}", Sha256::digest(bytes));
    if digest != entry.archive_sha256 {
        return Err(PackError::Hash);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(bytes: &[u8]) -> CatalogEntry {
        CatalogEntry {
            id: "vlc".into(),
            version: "3.0.24 Vetinari".into(),
            slot: "3.0.24".into(),
            arch: "x64".into(),
            url: "https://example.invalid/packs/vlc/3.0.24/x64/payload.zip".into(),
            archive_sha256: format!("{:x}", Sha256::digest(bytes)),
            archive_len: bytes.len() as u64,
            unpacked_len: 0,
            file_count: 0,
            files: Vec::new(),
            dll_sha256: String::new(),
            source: "test".into(),
        }
    }

    #[test]
    fn a_verified_archive_is_accepted_and_a_changed_byte_is_not() {
        let bytes = b"payload";
        let entry = entry(bytes);
        verify_bytes(bytes, &entry).unwrap();
        let mut damaged = bytes.to_vec();
        damaged[0] ^= 0xFF;
        assert!(matches!(
            verify_bytes(&damaged, &entry),
            Err(PackError::Hash)
        ));
    }

    #[test]
    fn an_archive_that_is_not_the_declared_length_is_refused() {
        let entry = entry(b"payload");
        let error = verify_bytes(b"short", &entry).unwrap_err();
        assert!(matches!(
            error,
            PackError::Length {
                expected: 7,
                actual: 5
            }
        ));
    }

    #[test]
    fn the_catalog_parses_the_pack_rows() {
        let catalog: Catalog = serde_json::from_str(
            r#"{"schema":1,"packs":[
                {"id":"vlc","version":"3.0.24 Vetinari","slot":"3.0.24","arch":"x64",
                 "url":"https://x/packs/vlc/3.0.24/x64/payload.zip",
                 "archive_sha256":"00","archive_len":1,"unpacked_len":2,"file_count":0,
                 "files":[{"path":"libvlc.dll","size":1,"sha256":"11"}]},
                {"id":"pdfium","version":"160.0.8193.0","slot":"160.0.8193.0","arch":"x64",
                 "url":"https://x/packs/pdfium/160.0.8193.0/x64/payload.zip",
                 "archive_sha256":"22","archive_len":3,"unpacked_len":4,"file_count":1,
                 "dll_sha256":"33"}]}"#,
        )
        .unwrap();
        assert_eq!(catalog.packs.len(), 2);
        assert_eq!(catalog.packs[0].files.len(), 1);
        assert_eq!(catalog.packs[1].dll_sha256, "33");
    }

    /// Drawing reads the cached answer; a fresh install stores "installed" without hashing.
    #[test]
    fn the_installed_answer_is_cached_per_pack() {
        reset_installed_cache();
        assert_eq!(installed_cached(PackId::Vlc), None);
        note_installed(PackId::Vlc);
        assert_eq!(installed_cached(PackId::Vlc), Some(true));
        assert_eq!(installed_cached(PackId::Pdfium), None);
        reset_installed_cache();
    }
}
