use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, OpenOptions};
use std::io::Read as _;
use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use parking_lot::Mutex;

use sha2::{Digest, Sha256};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
};

pub(crate) const VLC_VERSION: &str = "3.0.24";
const PINNED_VERSION: &str = "3.0.24 Vetinari";
const ARCH: &str = if cfg!(target_arch = "aarch64") {
    "arm64"
} else {
    "x64"
};

const EMBEDDED_MAX_ARCHIVE_BYTES: usize = 38_504_113;
const EMBEDDED_MAX_EXTRACTED_BYTES: u64 = 82_514_438;
const EMBEDDED_MAX_FILE_BYTES: u64 = 18_907_072;
const EMBEDDED_MAX_MANIFEST_BYTES: u64 = 43_466;
const EMBEDDED_MAX_FILE_COUNT: usize = 243;
const EMBEDDED_MAX_PATH_BYTES: usize = 58;
const MAX_ARCHIVE_BYTES: usize = EMBEDDED_MAX_ARCHIVE_BYTES.next_power_of_two();
const MAX_EXTRACTED_BYTES: u64 = EMBEDDED_MAX_EXTRACTED_BYTES.next_power_of_two();
const MAX_FILE_BYTES: u64 = EMBEDDED_MAX_FILE_BYTES.next_power_of_two();
const MAX_MANIFEST_BYTES: u64 = EMBEDDED_MAX_MANIFEST_BYTES.next_power_of_two();
const MAX_FILE_COUNT: usize = EMBEDDED_MAX_FILE_COUNT.next_power_of_two();
const MAX_PATH_BYTES: usize = EMBEDDED_MAX_PATH_BYTES.next_power_of_two();
const REQUIRED_FILES: &[&str] = &[
    "libvlc.dll",
    "libvlccore.dll",
    "plugins/codec/libavcodec_plugin.dll",
    "plugins/video_output/libvmem_plugin.dll",
    "plugins/video_filter/libblend_plugin.dll",
    "plugins/video_chroma/libswscale_plugin.dll",
    "plugins/audio_output/libmmdevice_plugin.dll",
    "plugins/codec/liblibass_plugin.dll",
    "plugins/codec/libsubsdec_plugin.dll",
    "plugins/text_renderer/libfreetype_plugin.dll",
];

const fn payload() -> Option<&'static [u8]> {
    option_payload()
}

#[cfg(arke_vlc_payload)]
#[allow(
    clippy::unnecessary_wraps,
    reason = "a build without the payload has no bytes to hand back"
)]
const fn option_payload() -> Option<&'static [u8]> {
    const BYTES: &[u8] = include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/assets/vlc/",
        env!("ARKE_VLC_ARCH"),
        "/payload.zip"
    ));
    Some(BYTES)
}

#[cfg(not(arke_vlc_payload))]
#[allow(
    clippy::unnecessary_wraps,
    reason = "a build without the payload has no bytes to hand back"
)]
const fn option_payload() -> Option<&'static [u8]> {
    None
}

pub(crate) use crate::packs::{PackFile as PayloadFile, PackManifest as Manifest};

#[derive(Clone, Debug)]
pub(crate) struct Prepared {
    pub(crate) dir: PathBuf,
    /// The version the host must find once it loads the library ("" for a user-supplied runtime,
    /// whose version is only read inside the isolated host, never in this process).
    pub(crate) version: String,
    /// The identity the host verifies its loaded `libvlc.dll` against: the DLL's own SHA-256 for
    /// an official payload, or the literal `user-supplied` for an explicit user directory.
    pub(crate) manifest: String,
    /// Whether this came from the official payload; [`installed`] must not count a developer
    /// override as an installed pack.
    pub(crate) official: bool,
}

#[derive(Debug)]
pub(crate) enum RuntimeError {
    NotBundled,
    Corrupt(String),
    Unavailable(String),
}

impl std::fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotBundled => write!(
                f,
                "this build has no video engine; reinstall Arke from an official build"
            ),
            Self::Corrupt(reason) => write!(f, "the video engine's files are damaged ({reason})"),
            Self::Unavailable(reason) => write!(f, "the video engine can't be unpacked ({reason})"),
        }
    }
}

/// The runtime prepared once per process; [`installed`] reuses it instead of re-verifying.
static READY: OnceLock<Prepared> = OnceLock::new();
/// Serializes preparation so two callers don't unpack and publish twice.
static ATTEMPT: Mutex<()> = Mutex::new(());

/// Whether the official runtime for this build is already unpacked and verified. Reads only: no
/// download, no publish.
pub(crate) fn installed() -> bool {
    // `prepare` already verified this runtime; don't read the whole tree again.
    if let Some(prepared) = READY.get() {
        return prepared.official;
    }
    let Some(entry) = crate::packs::PackId::Vlc.entry() else {
        return false;
    };
    let Some(root) = cache_root() else {
        return false;
    };
    let manifest = entry.manifest();
    let dir = root
        .join(VLC_VERSION)
        .join(ARCH)
        .join(manifest_hash(&manifest));
    verified(&dir, &manifest).is_ok()
}

pub(crate) fn prepare() -> Result<&'static Prepared, RuntimeError> {
    attempt_cached(&READY, &ATTEMPT, prepare_once).map_err(|reason| {
        if reason.starts_with("not-bundled") {
            RuntimeError::NotBundled
        } else if let Some(rest) = reason.strip_prefix("unavailable: ") {
            RuntimeError::Unavailable(rest.to_string())
        } else {
            RuntimeError::Corrupt(reason)
        }
    })
}

/// One verified runtime per process, but a failed attempt is not remembered: the next caller
/// (a later open, after a disk/permission problem) tries again instead of replaying a stale error.
fn attempt_cached<T: Clone>(
    ready: &'static OnceLock<T>,
    attempt: &'static Mutex<()>,
    prepare: impl FnOnce() -> Result<T, String>,
) -> Result<&'static T, String> {
    if let Some(value) = ready.get() {
        return Ok(value);
    }
    let _guard = attempt.lock();
    if let Some(value) = ready.get() {
        return Ok(value);
    }
    let prepared = prepare()?;
    Ok(ready.get_or_init(|| prepared))
}

fn prepare_once() -> Result<Prepared, String> {
    if let Some(dir) = std::env::var_os("ARKE_VLC_RUNTIME_DIR") {
        let dir = PathBuf::from(dir);
        // Only the DLL's bytes are read here — never loaded — so a user replacement can't run
        // its code inside Arke's file-manager process. Version and identity are checked by the
        // host after it loads the library in the decoder process.
        let dll = dir.join("libvlc.dll");
        if dll.is_file() {
            sha256(&dll)?;
            log::warn!(
                "using the video runtime at {} (unofficial, not verified)",
                dir.display()
            );
            return Ok(Prepared {
                dir,
                version: String::new(),
                manifest: "user-supplied".into(),
                official: false,
            });
        }
    }

    let root = cache_root()
        .ok_or_else(|| "unavailable: no local application data folder for this user".to_string())?;
    // A full build (development, or `ARKE_EMBED_PAYLOADS`) keeps the bytes in the exe; a release
    // build carries only the catalog and fetches the pack on first use.
    let bytes = match payload() {
        Some(bytes) => bytes,
        None => {
            let entry = crate::packs::PackId::Vlc
                .entry()
                .ok_or_else(|| "not-bundled".to_string())?;
            let manifest = entry.manifest();
            let dir = root
                .join(VLC_VERSION)
                .join(ARCH)
                .join(manifest_hash(&manifest));
            if verified(&dir, &manifest).is_ok() {
                let dll_sha256 = sha256(&dir.join("libvlc.dll"))?;
                return Ok(Prepared {
                    dir,
                    version: manifest.version,
                    manifest: dll_sha256,
                    official: true,
                });
            }
            let bytes = crate::packs::load(crate::packs::PackId::Vlc)
                .map_err(|error| format!("unavailable: {error}"))?;
            let published = publish(&bytes, &root)?;
            if published.0 != dir {
                return Err("the video engine download does not match the catalog".to_string());
            }
            crate::packs::forget_archive(crate::packs::PackId::Vlc);
            let dll_sha256 = sha256(&published.0.join("libvlc.dll"))?;
            return Ok(Prepared {
                dir: published.0,
                version: published.1,
                manifest: dll_sha256,
                official: true,
            });
        }
    };
    let (dir, version, _, _) = publish(bytes, &root)?;
    let dll_sha256 = sha256(&dir.join("libvlc.dll"))?;
    Ok(Prepared {
        dir,
        version,
        manifest: dll_sha256,
        official: true,
    })
}

struct Inventory<'a> {
    files: BTreeMap<String, &'a PayloadFile>,
    directories: BTreeMap<String, String>,
}

impl<'a> Inventory<'a> {
    fn new(manifest: &'a Manifest) -> Result<Self, String> {
        if manifest.version != PINNED_VERSION || manifest.arch != ARCH {
            return Err("the manifest version or architecture is not this build's runtime".into());
        }
        if manifest.files.is_empty() || manifest.files.len() > MAX_FILE_COUNT {
            return Err("the manifest file count exceeds the embedded runtime budget".into());
        }
        let mut inventory = Self {
            files: BTreeMap::new(),
            directories: BTreeMap::new(),
        };
        let mut total = 0u64;
        for file in &manifest.files {
            safe_relative(&file.path)?;
            if file.sha256.len() != 64
                || !file
                    .sha256
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            {
                return Err(format!("{} has an invalid SHA-256", file.path));
            }
            total = total
                .checked_add(file.size)
                .ok_or("the manifest size overflows")?;
            if file.size > MAX_FILE_BYTES || total > MAX_EXTRACTED_BYTES {
                return Err("the manifest exceeds the embedded runtime byte budget".into());
            }
            let key = file.path.to_ascii_lowercase();
            if key == "manifest.json"
                || key.starts_with("manifest.json/")
                || inventory.files.insert(key, file).is_some()
            {
                return Err(format!("the manifest repeats or reserves {}", file.path));
            }
            let mut ancestor = file.path.as_str();
            while let Some((parent, _)) = ancestor.rsplit_once('/') {
                let key = parent.to_ascii_lowercase();
                if inventory
                    .directories
                    .get(&key)
                    .is_some_and(|name| name != parent)
                {
                    return Err(format!("the manifest aliases directory {parent}"));
                }
                inventory.directories.insert(key, parent.to_string());
                ancestor = parent;
            }
        }
        if inventory
            .files
            .keys()
            .any(|path| inventory.directories.contains_key(path))
        {
            return Err("the manifest uses a file as a directory".into());
        }
        for &essential in REQUIRED_FILES {
            if !inventory
                .files
                .get(essential)
                .is_some_and(|file| file.path == essential && file.size > 0)
            {
                return Err(format!("the manifest is missing {essential}"));
            }
        }
        Ok(inventory)
    }
}

fn safe_relative(path: &str) -> Result<PathBuf, String> {
    if path.is_empty() || path.len() > MAX_PATH_BYTES {
        return Err("the manifest has an empty or oversized path".into());
    }
    for part in path.split('/') {
        if part.is_empty()
            || part.ends_with(['.', ' '])
            || !part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._- ".contains(&b))
        {
            return Err(format!(
                "the manifest path {path:?} is not a canonical Windows path"
            ));
        }
        let base = part
            .split('.')
            .next()
            .unwrap_or_default()
            .trim_end()
            .to_ascii_uppercase();
        if matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            || ((base.starts_with("COM") || base.starts_with("LPT"))
                && base.len() == 4
                && matches!(base.as_bytes()[3], b'1'..=b'9'))
        {
            return Err(format!(
                "the manifest path {path:?} uses a reserved Windows name"
            ));
        }
    }
    Ok(PathBuf::from(path))
}

type Archive<'a> = zip::ZipArchive<std::io::Cursor<&'a [u8]>>;

fn read_archive(bytes: &[u8]) -> Result<(Archive<'_>, Manifest), String> {
    if bytes.len() > MAX_ARCHIVE_BYTES {
        return Err("the payload exceeds the embedded archive budget".into());
    }
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes))
        .map_err(|e| format!("the video engine payload is damaged: {e}"))?;
    if archive.len() > MAX_FILE_COUNT + 1 || archive.has_duplicate_names() {
        return Err("the payload has too many or duplicate entries".into());
    }
    archive
        .validate_header_consistency()
        .map_err(|e| format!("the payload headers disagree: {e}"))?;
    for index in 0..archive.len() {
        let entry = archive.by_index(index).map_err(|e| e.to_string())?;
        let name = entry.name().map_err(|e| e.to_string())?;
        safe_relative(&name)?;
        if entry.name_raw() != name.as_bytes()
            || !entry.is_file()
            || entry.is_symlink()
            || entry.encrypted()
            || entry.external_attributes() & (0x400 | 0x10 | 0x08) != 0
            || !matches!(
                (entry.external_attributes() >> 16) & 0o170_000,
                0 | 0o100_000
            )
            || entry
                .unix_mode()
                .is_some_and(|mode| !matches!(mode & 0o170_000, 0 | 0o100_000))
            || !matches!(
                entry.compression(),
                zip::CompressionMethod::Stored | zip::CompressionMethod::Deflated
            )
        {
            return Err(format!(
                "the payload entry {name} is not a plain runtime file"
            ));
        }
        let limit = if name == "manifest.json" {
            MAX_MANIFEST_BYTES
        } else {
            MAX_FILE_BYTES
        };
        if entry.size() > limit {
            return Err(format!("the payload entry {name} exceeds its byte budget"));
        }
    }
    let manifest = {
        let mut entry = archive
            .by_name("manifest.json")
            .map_err(|e| format!("the payload has no manifest: {e}"))?;
        let expected = entry.size();
        let mut text = Vec::new();
        (&mut entry)
            .take(MAX_MANIFEST_BYTES + 1)
            .read_to_end(&mut text)
            .map_err(|e| e.to_string())?;
        if text.len() as u64 != expected || text.len() as u64 > MAX_MANIFEST_BYTES {
            return Err("the manifest length is not its declared size".into());
        }
        serde_json::from_slice::<Manifest>(&text)
            .map_err(|e| format!("the manifest is malformed: {e}"))?
    };
    let inventory = Inventory::new(&manifest)?;
    if archive.len() != inventory.files.len() + 1 {
        return Err("the payload and manifest inventories differ".into());
    }
    let mut names = BTreeSet::new();
    for index in 0..archive.len() {
        let entry = archive.by_index(index).map_err(|e| e.to_string())?;
        let name = entry.name().map_err(|e| e.to_string())?;
        if !names.insert(name.to_ascii_lowercase()) {
            return Err(format!("the payload aliases {name}"));
        }
        if name == "manifest.json" {
            continue;
        }
        if !inventory
            .files
            .get(&name.to_ascii_lowercase())
            .is_some_and(|file| file.path == name && file.size == entry.size())
        {
            return Err(format!(
                "the payload entry {name} is unexpected or has the wrong size"
            ));
        }
    }
    Ok((archive, manifest))
}

fn publish(bytes: &[u8], root: &Path) -> Result<(PathBuf, String, String, bool), String> {
    let (mut archive, manifest) = read_archive(bytes)?;
    let hash = manifest_hash(&manifest);
    let parent = root.join(VLC_VERSION).join(ARCH);
    let target = parent.join(&hash);
    let _ancestors = pin_directories(&parent, true).map_err(|e| format!("unavailable: {e}"))?;
    let _lock = Lock::acquire(&parent.join(format!(".{hash}.prepare.lock")))
        .map_err(|e| format!("unavailable: {e}"))?;
    let started = std::time::Instant::now();
    let prepared = match std::fs::symlink_metadata(&target) {
        Ok(_) => {
            if verified(&target, &manifest).is_err() {
                // Builds before the lease repair wrote their marker inside the loadable tree.
                // Only that exact stale shape is removable; anything else is someone's evidence
                // and the identity stays untouched.
                migrate_legacy_markers(&target)?;
                verified(&target, &manifest).map_err(|e| {
                    format!("existing runtime retained without modification; lease-based recovery is pending: {e}")
                })?;
            }
            false
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            extract(&mut archive, &manifest, &target).map_err(|e| format!("unavailable: {e}"))?;
            true
        }
        Err(e) => return Err(format!("unavailable: {}: {e}", target.display())),
    };
    record_use(&parent, &hash)?;
    log::info!(
        "video runtime verified: {} files, prepared={prepared}, {} ms at {}",
        manifest.files.len(),
        started.elapsed().as_millis(),
        target.display()
    );
    Ok((target, manifest.version, hash, prepared))
}

/// Removes the exact legacy marker shape (`inuse-<pid>.lock`, a plain file directly in the
/// identity directory) whose process is gone. A live process's marker, a reparse entry, a
/// subdirectory, a nested marker or any other unexpected name stays and fails the call: the tree
/// is then retained untouched and the caller reports it.
fn migrate_legacy_markers(target: &Path) -> Result<(), String> {
    let entries = std::fs::read_dir(target).map_err(|e| format!("{}: {e}", target.display()))?;
    let mut stale = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(pid) = name
            .strip_prefix("inuse-")
            .and_then(|rest| rest.strip_suffix(".lock"))
            .filter(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|rest| rest.parse::<u32>().ok())
        else {
            continue;
        };
        let path = entry.path();
        let Ok(link) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if link.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 || !link.is_file() {
            continue;
        }
        if pid == std::process::id() || pid_alive(pid) {
            return Err(format!(
                "existing runtime is in use by pid {pid}; retained without modification"
            ));
        }
        stale.push(path);
    }
    for path in stale {
        std::fs::remove_file(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(())
}

/// Whether `pid` is a live process; only the legacy-marker migration asks.
fn pid_alive(pid: u32) -> bool {
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    // SAFETY: opening a process for a status query; a null handle means "gone or no access", which
    // is treated as not in use.
    let Ok(process) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
    else {
        return false;
    };
    let mut code = 0u32;
    // SAFETY: the handle is valid until closed below.
    let alive = unsafe {
        windows::Win32::System::Threading::GetExitCodeProcess(process, &raw mut code).is_ok()
            && code == 259 // STILL_ACTIVE
    };
    // SAFETY: closing once.
    unsafe {
        let _ = windows::Win32::Foundation::CloseHandle(process);
    }
    alive
}

fn manifest_hash(manifest: &Manifest) -> String {
    let mut hasher = Sha256::new();
    hasher.update(manifest.version.as_bytes());
    hasher.update([0]);
    hasher.update(manifest.arch.as_bytes());
    for file in &manifest.files {
        hasher.update([0]);
        hasher.update(file.path.as_bytes());
        hasher.update(file.size.to_le_bytes());
        hasher.update(file.sha256.as_bytes());
    }
    format!("{:x}", hasher.finalize())[..32].to_string()
}

fn cache_root() -> Option<PathBuf> {
    Some(crate::paths::local_dir()?.join("runtimes").join("vlc"))
}

fn plain_metadata(file: &File, directory: bool) -> Result<std::fs::Metadata, String> {
    let metadata = file.metadata().map_err(|e| e.to_string())?;
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
        || if directory {
            !metadata.is_dir()
        } else {
            !metadata.is_file()
        }
    {
        return Err("the cache contains a reparse point or an unexpected object type".into());
    }
    Ok(metadata)
}

fn open_directory(path: &Path, rename: bool) -> Result<File, String> {
    let file = OpenOptions::new()
        .access_mode(
            FILE_READ_ATTRIBUTES.0
                | if rename {
                    windows::Win32::Storage::FileSystem::DELETE.0
                } else {
                    0
                },
        )
        .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0 | FILE_FLAG_BACKUP_SEMANTICS.0)
        .open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    plain_metadata(&file, true)?;
    Ok(file)
}

fn pin_directories(path: &Path, create: bool) -> Result<Vec<File>, String> {
    if !path.is_absolute() {
        return Err("the cache path must be absolute".into());
    }
    let mut current = PathBuf::new();
    let mut pins = Vec::new();
    for component in path.components() {
        match component {
            Component::Prefix(_) => {
                current.push(component);
                continue;
            }
            Component::RootDir | Component::Normal(_) => current.push(component),
            _ => return Err("the cache path must not traverse directories".into()),
        }
        if create {
            match std::fs::symlink_metadata(&current) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    match std::fs::create_dir(&current) {
                        Ok(()) => (),
                        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
                        Err(e) => return Err(format!("{}: {e}", current.display())),
                    }
                }
                Err(e) => return Err(format!("{}: {e}", current.display())),
                Ok(_) => (),
            }
        }
        pins.push(open_directory(&current, false)?);
    }
    Ok(pins)
}

fn open_regular(path: &Path, create: bool) -> Result<File, String> {
    let file = OpenOptions::new()
        .read(true)
        .write(create)
        .create_new(create)
        .share_mode(FILE_SHARE_READ.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0 | FILE_FLAG_BACKUP_SEMANTICS.0)
        .open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    plain_metadata(&file, false)?;
    Ok(file)
}

fn unique_staging(parent: &Path) -> Result<(PathBuf, File), String> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_nanos();
    for _ in 0..32 {
        let serial = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = parent.join(format!(
            ".staging-{}-{timestamp}-{serial}",
            std::process::id()
        ));
        match std::fs::create_dir(&path) {
            Ok(()) => {
                let pin = open_directory(&path, true)?;
                return Ok((path, pin));
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(format!("{}: {e}", path.display())),
        }
    }
    Err("could not reserve a unique staging directory".into())
}

fn extract(archive: &mut Archive<'_>, manifest: &Manifest, target: &Path) -> Result<(), String> {
    let inventory = Inventory::new(manifest)?;
    let parent = target.parent().ok_or("the cache path is unusable")?;
    let (staging, staging_pin) = unique_staging(parent)?;
    let result = (|| {
        let mut pins = Vec::new();
        for directory in inventory.directories.values() {
            let path = staging.join(directory);
            std::fs::create_dir(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            pins.push(open_directory(&path, false)?);
        }
        for file in &manifest.files {
            let destination = staging.join(&file.path);
            let mut entry = archive.by_name(&file.path).map_err(|e| e.to_string())?;
            let mut out = open_regular(&destination, true)?;
            let written = std::io::copy(&mut (&mut entry).take(file.size + 1), &mut out)
                .map_err(|e| format!("{}: {e}", destination.display()))?;
            if written != file.size {
                return Err(format!("the payload's {} has a deceptive size", file.path));
            }
            out.sync_all().map_err(|e| e.to_string())?;
        }
        verify_contents(&staging, &inventory)?;
        drop(pins);
        rename_staging(&staging_pin, target)
    })();
    result.map_err(|e| format!("{e}; staging evidence retained at {}", staging.display()))
}

fn rename_staging(staging: &File, target: &Path) -> Result<(), String> {
    use std::os::windows::{ffi::OsStrExt as _, io::AsRawHandle as _};
    use windows::Win32::Storage::FileSystem::{
        FILE_RENAME_INFO, FileRenameInfo, SetFileInformationByHandle,
    };
    let name: Vec<u16> = target.as_os_str().encode_wide().collect();
    let name_bytes = name
        .len()
        .checked_mul(2)
        .ok_or("the publication path is too long")?;
    let size = std::mem::size_of::<FILE_RENAME_INFO>()
        .checked_add(name_bytes)
        .ok_or("the publication path is too long")?;
    let size_u32 = u32::try_from(size).map_err(|e| e.to_string())?;
    let mut buffer = vec![0usize; size.div_ceil(std::mem::size_of::<usize>())];
    // SAFETY: the aligned zeroed buffer covers FILE_RENAME_INFO and the complete UTF-16 name.
    // The live staging handle has DELETE access; ReplaceIfExists remains false. Renaming by this
    // handle retains the no-delete-sharing pin and cannot replace an existing target.
    unsafe {
        let info = buffer.as_mut_ptr().cast::<FILE_RENAME_INFO>();
        (*info).FileNameLength = u32::try_from(name_bytes).map_err(|e| e.to_string())?;
        std::ptr::copy_nonoverlapping(
            name.as_ptr(),
            std::ptr::addr_of_mut!((*info).FileName).cast::<u16>(),
            name.len(),
        );
        SetFileInformationByHandle(
            windows::Win32::Foundation::HANDLE(staging.as_raw_handle()),
            FileRenameInfo,
            info.cast(),
            size_u32,
        )
        .map_err(|e| format!("{}: {e}", target.display()))
    }
}

fn verified(dir: &Path, manifest: &Manifest) -> Result<(), String> {
    let inventory = Inventory::new(manifest)?;
    let _ancestors = pin_directories(dir, false)?;
    verify_contents(dir, &inventory)
}

fn verify_contents(dir: &Path, inventory: &Inventory<'_>) -> Result<(), String> {
    let mut pending = vec![String::new()];
    let mut seen_files = BTreeSet::new();
    let mut seen_directories = BTreeSet::new();
    let mut pins = Vec::new();
    while let Some(relative) = pending.pop() {
        for entry in std::fs::read_dir(dir.join(&relative)).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            let Ok(name) = entry.file_name().into_string() else {
                return Err("the cache has a noncanonical name".into());
            };
            let name = if relative.is_empty() {
                name
            } else {
                format!("{relative}/{name}")
            };
            safe_relative(&name)?;
            let key = name.to_ascii_lowercase();
            if let Some(expected) = inventory.directories.get(&key) {
                if &name != expected || !seen_directories.insert(key) {
                    return Err(format!("the cache aliases directory {name}"));
                }
                pins.push(open_directory(&entry.path(), false)?);
                pending.push(name);
            } else if let Some(expected) = inventory.files.get(&key) {
                if name != expected.path || !seen_files.insert(key) {
                    return Err(format!("the cache aliases file {name}"));
                }
                let mut file = open_regular(&entry.path(), false)?;
                if plain_metadata(&file, false)?.len() != expected.size {
                    return Err(format!("{name} has the wrong size"));
                }
                let (size, digest) = hash_file(&mut file, expected.size)?;
                if size != expected.size || digest != expected.sha256 {
                    return Err(format!("{name} does not match the manifest"));
                }
            } else {
                return Err(format!("the cache contains unexpected entry {name}"));
            }
        }
    }
    if seen_files.len() != inventory.files.len()
        || seen_directories.len() != inventory.directories.len()
    {
        return Err("the cache is missing runtime files or directories".into());
    }
    Ok(())
}

/// The SHA-256 of one whole file — the identity the host checks its loaded library against.
pub(crate) fn file_sha256(path: &Path) -> Result<String, String> {
    sha256(path)
}

fn sha256(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    hash_file(&mut file, u64::MAX >> 1).map(|(_, digest)| digest)
}

fn hash_file(file: &mut File, expected: u64) -> Result<(u64, String), String> {
    let mut bounded = file.take(expected.checked_add(1).ok_or("file size overflow")?);
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    let mut size = 0u64;
    loop {
        let read = bounded.read(&mut buffer).map_err(|e| e.to_string())?;
        if read == 0 {
            break;
        }
        size += read as u64;
        hasher.update(&buffer[..read]);
    }
    Ok((size, format!("{:x}", hasher.finalize())))
}

fn record_use(parent: &Path, hash: &str) -> Result<(), String> {
    use std::io::Write as _;
    let path = parent.join(format!(".{hash}.inuse-{}.lock", std::process::id()));
    match std::fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let mut file = open_regular(&path, true)?;
            file.write_all(b"historical use marker; not an OS-held lease\n")
                .map_err(|e| e.to_string())?;
        }
        Ok(_) => {
            open_regular(&path, false)?;
        }
        Err(e) => return Err(e.to_string()),
    }
    Ok(())
}

struct Lock {
    _file: File,
}

impl Lock {
    fn acquire(path: &Path) -> Result<Self, String> {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        loop {
            match OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .share_mode(0)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0 | FILE_FLAG_BACKUP_SEMANTICS.0)
                .open(path)
            {
                Ok(file) => {
                    plain_metadata(&file, false)?;
                    return Ok(Self { _file: file });
                }
                Err(e) if matches!(e.raw_os_error(), Some(32 | 33)) => {
                    if std::time::Instant::now() >= deadline {
                        return Err("another Arke is preparing the video engine".into());
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(e) => return Err(format!("{}: {e}", path.display())),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    const FILES: &[(&str, &[u8])] = &[
        ("libvlc.dll", b"libvlc"),
        ("libvlccore.dll", b"core"),
        ("plugins/codec/libavcodec_plugin.dll", b"codec"),
        ("plugins/video_output/libvmem_plugin.dll", b"vmem"),
        ("plugins/video_filter/libblend_plugin.dll", b"blend"),
        ("plugins/video_chroma/libswscale_plugin.dll", b"scale"),
        ("plugins/audio_output/libmmdevice_plugin.dll", b"audio"),
        ("plugins/codec/liblibass_plugin.dll", b"ass"),
        ("plugins/codec/libsubsdec_plugin.dll", b"subtitle"),
        ("plugins/text_renderer/libfreetype_plugin.dll", b"text"),
    ];

    fn manifest(files: &[(&str, &[u8])]) -> Manifest {
        Manifest {
            version: PINNED_VERSION.into(),
            arch: ARCH.into(),
            source: "test".into(),
            files: files
                .iter()
                .map(|(path, bytes)| PayloadFile {
                    path: (*path).into(),
                    size: bytes.len() as u64,
                    sha256: format!("{:x}", Sha256::digest(bytes)),
                })
                .collect(),
        }
    }

    fn test_payload(manifest: &Manifest, files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        zip.start_file("manifest.json", options).unwrap();
        zip.write_all(&serde_json::to_vec(manifest).unwrap())
            .unwrap();
        for (name, bytes) in files {
            zip.start_file(*name, options).unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap().into_inner()
    }

    fn target(root: &Path, manifest: &Manifest) -> PathBuf {
        root.join(VLC_VERSION)
            .join(ARCH)
            .join(manifest_hash(manifest))
    }

    #[test]
    fn a_payload_cannot_write_outside_its_directory() {
        for path in [
            "../outside.dll",
            "..\\escape.dll",
            "C:payload.dll",
            "C:/windows/a.dll",
            "\\\\server\\share\\x.dll",
            "/absolute.dll",
            "plugins\\codec\\x.dll",
            "plugins//a.dll",
            "plugins/./a.dll",
            "plugins/../../../x.dll",
            "plugins/hidden:x.dll",
            "a. /x.dll",
            "a./x.dll",
            "a /x.dll",
            "a\u{001f}.dll",
            "a\u{007f}.dll",
            "a?.dll",
            "a*.dll",
            "CON.dll",
            "con .dll",
            "prn",
            "AUX",
            "nul.txt",
            "COM1.dll",
            "lpt9",
            "COM\u{00b9}.dll",
            "CONIN$",
            "foo~1.dll",
            "",
            ".",
            "..",
            "plugins/",
            "a|b.dll",
            "a\"b.dll",
        ] {
            assert!(safe_relative(path).is_err(), "accepted {path:?}");
        }
        assert!(safe_relative("plugins/codec/libavcodec_plugin.dll").is_ok());
        assert!(safe_relative("COPYING.txt").is_ok());
    }

    #[test]
    fn manifest_aliases_and_ancestor_collisions_are_rejected_before_writes() {
        for paths in [
            vec!["libvlc.dll"],
            vec!["LIBVLC.dll"],
            vec!["plugins"],
            vec!["plugins/codec"],
            vec!["Plugins/extra_plugin.dll"],
            vec!["plugins/codec/libavcodec_plugin.dll/child"],
            vec!["manifest.json"],
            vec!["manifest.json/child"],
            vec!["new/child", "new"],
            vec!["New/a", "new/b"],
        ] {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().join("cache");
            let mut m = manifest(FILES);
            m.files.extend(paths.iter().map(|path| PayloadFile {
                path: (*path).into(),
                size: 0,
                sha256: format!("{:x}", Sha256::digest(b"")),
            }));
            assert!(
                publish(&test_payload(&m, FILES), &root).is_err(),
                "accepted {paths:?}"
            );
            assert!(!root.exists());
        }
    }

    #[test]
    fn manifest_identity_hashes_and_budgets_are_validated() {
        let base = manifest(FILES);
        let mut invalid = Vec::new();
        for version in ["3.0.24", "3.0.240 Vetinari", "3.0.24-rc2", "4.0.0"] {
            let mut m = base.clone();
            m.version = version.into();
            invalid.push(m);
        }
        let mut m = base.clone();
        m.arch = "foreign".into();
        invalid.push(m);
        for hash in ["00", &"A".repeat(64), &"z".repeat(64)] {
            let mut m = base.clone();
            m.files[0].sha256 = hash.into();
            invalid.push(m);
        }
        let mut m = base.clone();
        m.files[0].size = MAX_FILE_BYTES + 1;
        invalid.push(m);
        let mut m = base.clone();
        m.files[0].size = u64::MAX;
        invalid.push(m);
        let mut m = base.clone();
        m.files.retain(|f| f.path != "libvlccore.dll");
        invalid.push(m);
        let mut m = base.clone();
        m.files.retain(|f| !f.path.starts_with("plugins/"));
        invalid.push(m);
        let mut m = base.clone();
        m.files[0].size = 0;
        invalid.push(m);
        let mut m = base.clone();
        for index in 0..5 {
            m.files.push(PayloadFile {
                path: format!("large-{index}"),
                size: MAX_FILE_BYTES,
                sha256: "0".repeat(64),
            });
        }
        invalid.push(m);
        let mut m = base.clone();
        for index in 0..MAX_FILE_COUNT {
            m.files.push(PayloadFile {
                path: format!("file-{index}"),
                size: 0,
                sha256: "0".repeat(64),
            });
        }
        invalid.push(m);
        for m in invalid {
            assert!(Inventory::new(&m).is_err());
        }
        let temp = tempfile::tempdir().unwrap();
        let mut m = base;
        m.source = "x".repeat(MAX_MANIFEST_BYTES as usize);
        assert!(publish(&test_payload(&m, FILES), &temp.path().join("cache")).is_err());
        assert!(!temp.path().join("cache").exists());
    }

    #[test]
    fn corrupt_staging_is_never_published_and_publish_can_retry() {
        let temp = tempfile::tempdir().unwrap();
        let m = manifest(FILES);
        let mut bad_files = FILES.to_vec();
        bad_files[0].1 = b"LIBVLC";
        assert!(publish(&test_payload(&m, &bad_files), temp.path()).is_err());
        assert!(!target(temp.path(), &m).exists());
        let base = target(temp.path(), &m).parent().unwrap().to_path_buf();
        let stages: Vec<_> = std::fs::read_dir(&base)
            .unwrap()
            .map(Result::unwrap)
            .filter(|e| e.file_name().to_string_lossy().starts_with(".staging-"))
            .collect();
        assert_eq!(stages.len(), 1);
        assert_eq!(
            std::fs::read(stages[0].path().join("libvlc.dll")).unwrap(),
            b"LIBVLC"
        );
        let (dir, _, _, prepared) = publish(&test_payload(&m, FILES), temp.path()).unwrap();
        assert!(prepared);
        verified(&dir, &m).unwrap();
        assert!(stages[0].path().exists());
        assert!(!publish(&test_payload(&m, FILES), temp.path()).unwrap().3);
    }

    #[test]
    fn damaged_existing_runtime_is_retained_not_rebuilt() {
        let temp = tempfile::tempdir().unwrap();
        let m = manifest(FILES);
        let payload = test_payload(&m, FILES);
        let (dir, _, _, _) = publish(&payload, temp.path()).unwrap();
        std::fs::write(dir.join("libvlc.dll"), b"LIBVLC").unwrap();
        let error = publish(&payload, temp.path()).unwrap_err();
        assert!(error.contains("retained without modification"));
        assert_eq!(std::fs::read(dir.join("libvlc.dll")).unwrap(), b"LIBVLC");
        std::fs::write(dir.join("libvlc.dll"), b"libvlc").unwrap();
        std::fs::remove_file(dir.join(FILES[2].0)).unwrap();
        assert!(publish(&payload, temp.path()).is_err());
        assert!(!dir.join(FILES[2].0).exists());
    }

    #[test]
    fn unexpected_files_directories_and_marker_dlls_are_rejected() {
        let m = manifest(FILES);
        // `inuse-<pid>.lock` is the one migratable legacy shape and has its own test below.
        for extra in [
            "extra.dll",
            "inuse-123.dll",
            "plugins/codec/extra.dll",
            "plugins/extra-directory/",
        ] {
            let temp = tempfile::tempdir().unwrap();
            let payload = test_payload(&m, FILES);
            let (dir, _, _, _) = publish(&payload, temp.path()).unwrap();
            let path = dir.join(extra.trim_end_matches('/'));
            if extra.ends_with('/') {
                std::fs::create_dir(&path).unwrap();
            } else {
                std::fs::write(&path, b"unexpected").unwrap();
            }
            assert!(verified(&dir, &m).is_err(), "accepted {extra}");
            assert!(publish(&payload, temp.path()).is_err());
            assert!(path.exists());
        }
    }

    #[test]
    fn cache_case_aliases_are_rejected() {
        let temp = tempfile::tempdir().unwrap();
        let m = manifest(FILES);
        let (dir, _, _, _) = publish(&test_payload(&m, FILES), temp.path()).unwrap();
        std::fs::rename(dir.join("libvlc.dll"), dir.join("temp.dll")).unwrap();
        std::fs::rename(dir.join("temp.dll"), dir.join("LIBVLC.dll")).unwrap();
        assert!(verified(&dir, &m).is_err());
    }

    #[test]
    fn unknown_cache_and_old_pid_staging_are_never_cleaned() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().join(VLC_VERSION).join(ARCH);
        let old = base.join(format!(".staging-{}", std::process::id()));
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("evidence"), b"keep").unwrap();
        let unknown = base.join("unknown");
        std::fs::create_dir(&unknown).unwrap();
        std::fs::write(unknown.join("inuse-4294967295.lock"), b"historical").unwrap();
        let m = manifest(FILES);
        publish(&test_payload(&m, FILES), temp.path()).unwrap();
        assert_eq!(std::fs::read(old.join("evidence")).unwrap(), b"keep");
        assert!(unknown.join("inuse-4294967295.lock").exists());
    }

    #[test]
    fn publication_never_replaces_an_existing_target() {
        let temp = tempfile::tempdir().unwrap();
        let (staging, pin) = unique_staging(temp.path()).unwrap();
        let target = temp.path().join("target");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("evidence"), b"keep").unwrap();
        assert!(rename_staging(&pin, &target).is_err());
        assert!(staging.exists());
        assert_eq!(std::fs::read(target.join("evidence")).unwrap(), b"keep");
    }

    #[test]
    fn pinned_directories_and_open_files_cannot_be_replaced() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("pinned");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("file"), b"original").unwrap();
        let pins = pin_directories(&dir, false).unwrap();
        let mut file = open_regular(&dir.join("file"), false).unwrap();
        assert!(std::fs::rename(&dir, temp.path().join("moved")).is_err());
        assert!(std::fs::write(dir.join("file"), b"changed").is_err());
        assert!(std::fs::remove_file(dir.join("file")).is_err());
        assert_eq!(
            hash_file(&mut file, 8).unwrap(),
            (8, format!("{:x}", Sha256::digest(b"original")))
        );
        drop(file);
        drop(pins);
    }

    #[test]
    #[allow(
        clippy::print_stdout,
        reason = "the child reports publication to the parent test"
    )]
    fn two_processes_publish_one_runtime() {
        if let Ok(root) = std::env::var("ARKE_RUNTIME_PUBLISH_CHILD") {
            let mut signal = [0u8; 1];
            println!("CHILD READY");
            std::io::stdout().flush().unwrap();
            std::io::stdin().read_exact(&mut signal).unwrap();
            assert_eq!(signal, [1]);
            let m = manifest(FILES);
            let (dir, _, _, prepared) =
                publish(&test_payload(&m, FILES), Path::new(&root)).unwrap();
            println!(
                "CHILD OK prepared={prepared} dir={}",
                dir.file_name().unwrap().to_string_lossy()
            );
            return;
        }
        use std::io::BufRead as _;
        use std::process::{Command, Stdio};
        let temp = tempfile::tempdir().unwrap();
        let exe = std::env::current_exe().unwrap();
        let mut children: Vec<_> = (0..4)
            .map(|_| {
                Command::new(&exe)
                    .args([
                        "vlc_runtime::tests::two_processes_publish_one_runtime",
                        "--exact",
                        "--nocapture",
                        "--test-threads=1",
                    ])
                    .env("ARKE_RUNTIME_PUBLISH_CHILD", temp.path())
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap()
            })
            .collect();
        for child in &mut children {
            let mut output = std::io::BufReader::new(child.stdout.as_mut().unwrap());
            loop {
                let mut line = String::new();
                assert_ne!(output.read_line(&mut line).unwrap(), 0);
                if line.contains("CHILD READY") {
                    break;
                }
            }
        }
        for child in &mut children {
            child.stdin.take().unwrap().write_all(&[1]).unwrap();
        }
        let mut published = 0;
        for child in children {
            let result = child.wait_with_output().unwrap();
            let stdout = String::from_utf8_lossy(&result.stdout);
            assert!(
                result.status.success(),
                "{stdout}\n{}",
                String::from_utf8_lossy(&result.stderr)
            );
            assert!(stdout.contains("CHILD OK"), "{stdout}");
            published += usize::from(stdout.contains("prepared=true"));
        }
        assert_eq!(published, 1);
        let m = manifest(FILES);
        let dir = target(temp.path(), &m);
        verified(&dir, &m).unwrap();
        let directories: Vec<_> = std::fs::read_dir(dir.parent().unwrap())
            .unwrap()
            .map(Result::unwrap)
            .filter(|e| e.file_type().unwrap().is_dir())
            .map(|e| e.path())
            .collect();
        assert_eq!(directories, vec![dir]);
    }

    fn entry_headers(bytes: &[u8], name: &str) -> (usize, usize) {
        let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
        let entry = archive.by_name(name).unwrap();
        (
            usize::try_from(entry.header_start()).unwrap(),
            usize::try_from(entry.central_header_start()).unwrap(),
        )
    }

    fn rename_zip_entry(bytes: &mut [u8], old: &str, new: &str) {
        assert_eq!(old.len(), new.len());
        let (local, central) = entry_headers(bytes, old);
        bytes[local + 30..local + 30 + old.len()].copy_from_slice(new.as_bytes());
        bytes[central + 46..central + 46 + old.len()].copy_from_slice(new.as_bytes());
    }

    #[test]
    fn duplicate_zip_names_and_duplicate_manifests_are_rejected() {
        let m = manifest(FILES);
        for (old, duplicate) in [
            ("libvlx.dll", "libvlc.dll"),
            ("manifesz.json", "manifest.json"),
        ] {
            let mut files = FILES.to_vec();
            files.push((old, b"extra"));
            let mut bytes = test_payload(&m, &files);
            rename_zip_entry(&mut bytes, old, duplicate);
            let archive = zip::ZipArchive::new(std::io::Cursor::new(&bytes)).unwrap();
            assert!(archive.has_duplicate_names());
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().join("cache");
            assert!(publish(&bytes, &root).is_err());
            assert!(!root.exists());
        }
    }

    #[test]
    fn unexpected_missing_case_aliased_and_unsafe_zip_entries_are_rejected() {
        let m = manifest(FILES);
        for replacement in [
            "LIBVLC.dll",
            "../bad.dll",
            "nulxxx:xx",
            "CON.dll",
            "extra.dll",
        ] {
            let mut files = FILES.to_vec();
            files[0].0 = replacement;
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().join("cache");
            assert!(
                publish(&test_payload(&m, &files), &root).is_err(),
                "accepted {replacement}"
            );
            assert!(!root.exists());
        }
        let mut files = FILES.to_vec();
        files.pop();
        assert!(read_archive(&test_payload(&m, &files)).is_err());
        let mut bytes = test_payload(&m, FILES);
        let (local, _) = entry_headers(&bytes, "libvlc.dll");
        bytes[local + 30] = b'X';
        assert!(read_archive(&bytes).is_err());
    }

    #[test]
    fn zip_links_reparse_and_special_file_types_are_rejected() {
        let m = manifest(FILES);
        for (system, attributes) in [
            (3u8, 0o120_777u32 << 16),
            (3, 0o020_666 << 16),
            (3, 0o010_666 << 16),
            (3, 0o040_755 << 16),
            (0, 0x400),
            (0, 0x10),
            (0, 0x08),
        ] {
            let mut bytes = test_payload(&m, FILES);
            let (_, central) = entry_headers(&bytes, "libvlc.dll");
            bytes[central + 5] = system;
            bytes[central + 38..central + 42].copy_from_slice(&attributes.to_le_bytes());
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().join("cache");
            assert!(
                publish(&bytes, &root).is_err(),
                "accepted attributes {attributes:x}"
            );
            assert!(!root.exists());
        }
    }

    #[test]
    fn oversized_and_deceptive_zip_lengths_never_publish() {
        let m = manifest(FILES);
        for (name, size) in [
            ("libvlc.dll", MAX_FILE_BYTES + 1),
            ("manifest.json", MAX_MANIFEST_BYTES + 1),
        ] {
            let mut bytes = test_payload(&m, FILES);
            let (local, central) = entry_headers(&bytes, name);
            let size = u32::try_from(size).unwrap().to_le_bytes();
            bytes[local + 22..local + 26].copy_from_slice(&size);
            bytes[central + 24..central + 28].copy_from_slice(&size);
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().join("cache");
            assert!(publish(&bytes, &root).is_err());
            assert!(!root.exists());
        }
        let mut files = FILES.to_vec();
        files[0].1 = b"libvlc undeclared bytes";
        let mut bytes = test_payload(&m, &files);
        let (local, central) = entry_headers(&bytes, "libvlc.dll");
        bytes[local + 22..local + 26].copy_from_slice(&6u32.to_le_bytes());
        bytes[central + 24..central + 28].copy_from_slice(&6u32.to_le_bytes());
        let temp = tempfile::tempdir().unwrap();
        assert!(publish(&bytes, temp.path()).is_err());
        assert!(!target(temp.path(), &m).exists());
        let base = target(temp.path(), &m).parent().unwrap().to_path_buf();
        if base.exists() {
            for entry in std::fs::read_dir(&base).unwrap().map(Result::unwrap) {
                if entry.file_name().to_string_lossy().starts_with(".staging-") {
                    if let Ok(metadata) = std::fs::metadata(entry.path().join("libvlc.dll")) {
                        assert!(metadata.len() <= 7);
                    }
                }
            }
        }
    }

    #[test]
    fn required_runtime_components_cannot_be_empty_or_missing() {
        for required in REQUIRED_FILES {
            let mut m = manifest(FILES);
            m.files.retain(|file| file.path != *required);
            assert!(Inventory::new(&m).is_err(), "accepted missing {required}");
            let mut m = manifest(FILES);
            m.files
                .iter_mut()
                .find(|file| file.path == *required)
                .unwrap()
                .size = 0;
            assert!(Inventory::new(&m).is_err(), "accepted empty {required}");
        }
    }

    #[test]
    fn historical_markers_are_outside_the_loadable_tree() {
        let temp = tempfile::tempdir().unwrap();
        let m = manifest(FILES);
        let (dir, _, hash, _) = publish(&test_payload(&m, FILES), temp.path()).unwrap();
        verified(&dir, &m).unwrap();
        let marker = dir
            .parent()
            .unwrap()
            .join(format!(".{hash}.inuse-{}.lock", std::process::id()));
        assert_eq!(
            std::fs::read(marker).unwrap(),
            b"historical use marker; not an OS-held lease\n"
        );
        assert!(
            !dir.join(format!("inuse-{}.lock", std::process::id()))
                .exists()
        );
    }

    #[test]
    fn a_failed_preparation_is_retried_not_cached() {
        use std::sync::OnceLock;
        use std::sync::atomic::{AtomicU32, Ordering};
        static READY: OnceLock<u32> = OnceLock::new();
        static ATTEMPT: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
        static CALLS: AtomicU32 = AtomicU32::new(0);
        let attempt = || {
            CALLS.fetch_add(1, Ordering::Relaxed);
            if CALLS.load(Ordering::Relaxed) == 1 {
                Err("unavailable: disk".to_string())
            } else {
                Ok(7_u32)
            }
        };
        assert!(attempt_cached(&READY, &ATTEMPT, attempt).is_err());
        assert_eq!(attempt_cached(&READY, &ATTEMPT, attempt).copied(), Ok(7));
        let never = || panic!("a cached success must not attempt again");
        assert_eq!(attempt_cached(&READY, &ATTEMPT, never).copied(), Ok(7));
        assert_eq!(CALLS.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn legacy_stale_markers_migrate_but_live_or_odd_ones_are_retained() {
        let temp = tempfile::tempdir().unwrap();
        let m = manifest(FILES);
        let payload = test_payload(&m, FILES);
        let (dir, _, _, _) = publish(&payload, temp.path()).unwrap();
        assert!(!publish(&payload, temp.path()).unwrap().3);

        // The exact old shape with a dead pid: removed, and the runtime is reusable again.
        let stale = dir.join("inuse-4294967295.lock");
        std::fs::write(&stale, b"arke").unwrap();
        assert!(!publish(&payload, temp.path()).unwrap().3);
        assert!(!stale.exists());

        // A live process's marker keeps the tree untouched.
        let live = dir.join(format!("inuse-{}.lock", std::process::id()));
        std::fs::write(&live, b"arke").unwrap();
        assert!(publish(&payload, temp.path()).is_err());
        assert!(live.exists());
        std::fs::remove_file(&live).unwrap();

        // Anything else unexpected is evidence, not a marker: retained as before.
        for odd in [
            "inuse-abc.lock",
            "inuse.lock",
            "inuse-12.lock.bak",
            "notes.txt",
        ] {
            let path = dir.join(odd);
            std::fs::write(&path, b"keep").unwrap();
            assert!(publish(&payload, temp.path()).is_err(), "accepted {odd}");
            assert!(path.exists(), "{odd} was removed");
            std::fs::remove_file(&path).unwrap();
        }
        // Markers only at the top level of the identity: a nested one still fails.
        let nested = dir.join(FILES[2].0).parent().unwrap().to_path_buf();
        let nested_marker = nested.join("inuse-4294967295.lock");
        std::fs::write(&nested_marker, b"nested").unwrap();
        assert!(publish(&payload, temp.path()).is_err());
        assert!(nested_marker.exists());
        std::fs::remove_file(&nested_marker).unwrap();
        assert!(!publish(&payload, temp.path()).unwrap().3);
    }

    #[test]
    fn interrupted_staging_and_unknown_target_are_preserved() {
        let temp = tempfile::tempdir().unwrap();
        let m = manifest(FILES);
        let dir = target(temp.path(), &m);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("unknown.dll"), b"keep").unwrap();
        assert!(publish(&test_payload(&m, FILES), temp.path()).is_err());
        assert_eq!(std::fs::read(dir.join("unknown.dll")).unwrap(), b"keep");
        assert!(!dir.join("libvlc.dll").exists());
    }

    struct ReparseEntry {
        path: PathBuf,
        directory: bool,
    }

    impl Drop for ReparseEntry {
        fn drop(&mut self) {
            if self.directory {
                let _ = std::fs::remove_dir(&self.path);
            } else {
                let _ = std::fs::remove_file(&self.path);
            }
        }
    }

    fn junction(target: &Path, path: &Path) -> ReparseEntry {
        let result = std::process::Command::new("cmd.exe")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(path)
            .arg(target)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "UNAVAILABLE: junction creation: {} {}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        assert_ne!(
            std::fs::symlink_metadata(path).unwrap().file_attributes()
                & FILE_ATTRIBUTE_REPARSE_POINT.0,
            0
        );
        ReparseEntry {
            path: path.into(),
            directory: true,
        }
    }

    #[test]
    #[ignore = "native Windows junction test; run explicitly and report unavailable capabilities"]
    fn windows_junction_cache_ancestor_never_receives_writes() {
        let temp = tempfile::tempdir().unwrap();
        let outside = temp.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("evidence"), b"keep").unwrap();
        let root = temp.path().join("cache");
        let _link = junction(&outside, &root);
        let m = manifest(FILES);
        assert!(publish(&test_payload(&m, FILES), &root).is_err());
        assert_eq!(std::fs::read(outside.join("evidence")).unwrap(), b"keep");
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 1);
    }

    #[test]
    #[ignore = "native Windows junction test; run explicitly and report unavailable capabilities"]
    fn windows_junction_inventory_entries_are_not_followed() {
        let temp = tempfile::tempdir().unwrap();
        let m = manifest(FILES);
        let (dir, _, _, _) = publish(&test_payload(&m, FILES), temp.path()).unwrap();
        let outside = temp.path().join("outside");
        std::fs::rename(dir.join("plugins"), &outside).unwrap();
        let _link = junction(&outside, &dir.join("plugins"));
        assert!(verified(&dir, &m).is_err());
        assert!(publish(&test_payload(&m, FILES), temp.path()).is_err());
        assert_eq!(
            std::fs::read(outside.join("codec/libavcodec_plugin.dll")).unwrap(),
            b"codec"
        );
    }

    #[test]
    #[ignore = "native Windows junction test; run explicitly and report unavailable capabilities"]
    fn windows_junction_target_is_retained_without_cleanup() {
        let temp = tempfile::tempdir().unwrap();
        let m = manifest(FILES);
        let outside = temp.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("evidence"), b"keep").unwrap();
        let dir = target(temp.path(), &m);
        std::fs::create_dir_all(dir.parent().unwrap()).unwrap();
        let _link = junction(&outside, &dir);
        assert!(publish(&test_payload(&m, FILES), temp.path()).is_err());
        assert_eq!(std::fs::read(outside.join("evidence")).unwrap(), b"keep");
    }

    #[test]
    #[ignore = "requires Windows symlink permission; unavailable is not a passing test"]
    fn windows_file_symlink_is_not_hashed_or_replaced() {
        let temp = tempfile::tempdir().unwrap();
        let m = manifest(FILES);
        let (dir, _, _, _) = publish(&test_payload(&m, FILES), temp.path()).unwrap();
        let outside = temp.path().join("outside.dll");
        std::fs::write(&outside, b"libvlc").unwrap();
        let path = dir.join("libvlc.dll");
        std::fs::remove_file(&path).unwrap();
        std::os::windows::fs::symlink_file(&outside, &path)
            .expect("UNAVAILABLE: Windows file symlink permission");
        let _link = ReparseEntry {
            path,
            directory: false,
        };
        assert!(verified(&dir, &m).is_err());
        assert!(publish(&test_payload(&m, FILES), temp.path()).is_err());
        assert_eq!(std::fs::read(&outside).unwrap(), b"libvlc");
    }

    #[test]
    #[ignore = "requires Windows symlink permission; unavailable is not a passing test"]
    fn windows_lock_reparse_entry_is_rejected_without_following() {
        let temp = tempfile::tempdir().unwrap();
        let m = manifest(FILES);
        let outside = temp.path().join("outside.lock");
        std::fs::write(&outside, b"keep").unwrap();
        let base = target(temp.path(), &m).parent().unwrap().to_path_buf();
        std::fs::create_dir_all(&base).unwrap();
        let path = base.join(format!(".{}.prepare.lock", manifest_hash(&m)));
        std::os::windows::fs::symlink_file(&outside, &path)
            .expect("UNAVAILABLE: Windows file symlink permission");
        let _link = ReparseEntry {
            path,
            directory: false,
        };
        assert!(publish(&test_payload(&m, FILES), temp.path()).is_err());
        assert_eq!(std::fs::read(&outside).unwrap(), b"keep");
    }

    #[test]
    #[cfg(arke_vlc_payload)]
    fn embedded_inventory_fits_the_explicit_runtime_budget() {
        let (_, manifest) = read_archive(payload().unwrap()).unwrap();
        assert_eq!(manifest.version, PINNED_VERSION);
        assert_eq!(manifest.arch, ARCH);
    }

    #[test]
    fn the_cache_identity_changes_with_the_payload() {
        let base = manifest(FILES);
        let mut changed = base.clone();
        changed.version = "different".into();
        assert_ne!(manifest_hash(&base), manifest_hash(&changed));
        let mut changed = base.clone();
        changed.arch = "different".into();
        assert_ne!(manifest_hash(&base), manifest_hash(&changed));
        let mut changed = base.clone();
        changed.files[0].size += 1;
        assert_ne!(manifest_hash(&base), manifest_hash(&changed));
        let mut changed = base.clone();
        changed.files.reverse();
        assert_ne!(manifest_hash(&base), manifest_hash(&changed));
    }
}
