//! The pinned PDFium runtime, prepared in a private directory before the PDF host loads it.
//!
//! The payload is a compressed `payload.zip` embedded in the executable (like the video
//! runtime), never a DLL from PATH or the install directory's search path. The host loads the
//! verified `pdfium.dll` with `LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR`; Arke's own process never loads
//! it, so a malicious PDF cannot run its code in the file-manager process.
//!
//! `ARKE_PDFIUM_DLL` is a development override: an explicit file is used as-is (and logged as
//! unofficial), so the engine can be iterated without repacking the payload.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use sha2::{Digest, Sha256};

/// The pinned engine version.
pub(crate) const PDFIUM_VERSION: &str = "160.0.8193.0";
/// Pinned x64 DLL (from `chromium/8193`); the ARM64 payload has its own manifest in the archive.
const DLL_SHA256: &str = if cfg!(target_arch = "aarch64") {
    "0f779e546b5675aa00044a43b8cbf96158f4f4e5d996a3ca0e73be64c9245567"
} else {
    "c77f05e64e9f096bf2f1259cb0223510463c895232e4aa4eca210a4f5c972341"
};
const ARCH: &str = if cfg!(target_arch = "aarch64") {
    "arm64"
} else {
    "x64"
};

#[derive(Clone, Debug)]
pub(crate) struct Prepared {
    pub(crate) dir: PathBuf,
}

/// Whether the pinned engine is already unpacked and verified. Reads only: no download.
pub(crate) fn installed() -> bool {
    let Some(root) = crate::paths::local_dir()
        .map(|dir| dir.join("pdfium").join(format!("{PDFIUM_VERSION}-{ARCH}")))
    else {
        return false;
    };
    let dll = root.join("pdfium.dll");
    dll.is_file() && sha256_file(&dll).is_ok_and(|hash| hash == pinned_sha())
}

pub(crate) fn prepare() -> Result<&'static Prepared, String> {
    static READY: OnceLock<Prepared> = OnceLock::new();
    static ATTEMPT: Mutex<()> = Mutex::new(());
    if let Some(ready) = READY.get() {
        return Ok(ready);
    }
    let _guard = ATTEMPT.lock().map_err(|_| "pdf runtime lock poisoned")?;
    if let Some(ready) = READY.get() {
        return Ok(ready);
    }
    let prepared = prepare_once()?;
    Ok(READY.get_or_init(|| prepared))
}

fn prepare_once() -> Result<Prepared, String> {
    if let Some(dll) = std::env::var_os("ARKE_PDFIUM_DLL") {
        let dll = PathBuf::from(dll);
        if !dll.is_file() {
            return Err(format!("ARKE_PDFIUM_DLL is not a file: {}", dll.display()));
        }
        log::warn!(
            "using the PDF engine at {} (development override, not verified)",
            dll.display()
        );
        let dir = dll
            .parent()
            .map(Path::to_path_buf)
            .ok_or("ARKE_PDFIUM_DLL has no parent directory")?;
        return Ok(Prepared { dir });
    }

    let root = crate::paths::local_dir()
        .ok_or_else(|| "unavailable: no local application data folder".to_string())?
        .join("pdfium")
        .join(format!("{PDFIUM_VERSION}-{ARCH}"));
    let dll = root.join("pdfium.dll");
    if dll.is_file() && sha256_file(&dll).is_ok_and(|hash| hash == pinned_sha()) {
        return Ok(Prepared { dir: root });
    }

    // A full build keeps the payload in the exe; a release build fetches the pack on first use.
    let embedded = payload();
    let downloaded = embedded.is_none();
    let bytes: std::borrow::Cow<'_, [u8]> = match embedded {
        Some(bytes) => std::borrow::Cow::Borrowed(bytes),
        None => {
            let entry = crate::packs::PackId::Pdfium
                .entry()
                .ok_or_else(|| "not-bundled".to_string())?;
            if !entry.dll_sha256.is_empty() && entry.dll_sha256 != pinned_sha() {
                log::warn!(
                    "the PDF engine catalog pins {}, this build expects {}",
                    entry.dll_sha256,
                    pinned_sha()
                );
            }
            std::borrow::Cow::Owned(
                crate::packs::load(crate::packs::PackId::Pdfium)
                    .map_err(|error| format!("unavailable: {error}"))?,
            )
        }
    };

    let lock_root = root.parent().unwrap_or(root.as_path());
    let _lock = lock(lock_root)?;
    if dll.is_file() && sha256_file(&dll).is_ok_and(|hash| hash == pinned_sha()) {
        return Ok(Prepared { dir: root });
    }
    extract(bytes.as_ref(), &root)?;
    if downloaded {
        crate::packs::forget_archive(crate::packs::PackId::Pdfium);
    }
    let hash = sha256_file(&dll)?;
    if hash != pinned_sha() {
        let _ = fs::remove_dir_all(&root);
        return Err(format!(
            "the PDF engine payload is damaged (pdfium.dll sha256 {hash}, expected {})",
            pinned_sha()
        ));
    }
    Ok(Prepared { dir: root })
}

fn pinned_sha() -> &'static str {
    DLL_SHA256
}

#[cfg(arke_pdfium_payload)]
fn payload() -> Option<&'static [u8]> {
    Some(include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/assets/pdfium/",
        env!("ARKE_PDFIUM_ARCH"),
        "/payload.zip"
    )))
}

#[cfg(not(arke_pdfium_payload))]
fn payload() -> Option<&'static [u8]> {
    None
}

fn extract(bytes: &[u8], root: &Path) -> Result<(), String> {
    let staging = root.with_extension("staging");
    let _ = fs::remove_dir_all(&staging);
    fs::create_dir_all(&staging).map_err(|e| format!("create {}: {e}", staging.display()))?;
    let mut archive =
        zip::ZipArchive::new(io::Cursor::new(bytes)).map_err(|e| format!("read payload: {e}"))?;
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|e| format!("read payload entry {index}: {e}"))?;
        let Some(relative) = entry.enclosed_name() else {
            return Err(format!(
                "payload entry has an unsafe path: {:?}",
                entry.name()
            ));
        };
        // The archive holds only the DLL and notices; nested directories are fine.
        let target = staging.join(relative);
        if entry.is_dir() {
            fs::create_dir_all(&target).map_err(|e| format!("create {}: {e}", target.display()))?;
            continue;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
        }
        let mut out =
            File::create(&target).map_err(|e| format!("create {}: {e}", target.display()))?;
        io::copy(&mut entry, &mut out).map_err(|e| format!("write {}: {e}", target.display()))?;
    }
    // Verify the DLL before publishing the directory; a partial or tampered archive never
    // becomes the runtime.
    let dll = staging.join("pdfium.dll");
    let hash = sha256_file(&dll)?;
    let manifest = read_manifest(&staging)?;
    if hash != manifest.dll_sha256 {
        let _ = fs::remove_dir_all(&staging);
        return Err("the PDF engine payload's manifest does not match pdfium.dll".into());
    }
    if !manifest.version.starts_with(PDFIUM_VERSION) || manifest.arch != ARCH {
        let _ = fs::remove_dir_all(&staging);
        return Err("the PDF engine payload is for another version or architecture".into());
    }
    // Replace the previous directory atomically enough for this single-process cache.
    let _ = fs::remove_dir_all(root);
    fs::rename(&staging, root).map_err(|e| format!("publish {}: {e}", root.display()))?;
    Ok(())
}

#[derive(serde::Deserialize)]
struct Manifest {
    version: String,
    arch: String,
    dll_sha256: String,
}

fn read_manifest(dir: &Path) -> Result<Manifest, String> {
    let text = fs::read_to_string(dir.join("manifest.json")).map_err(|e| e.to_string())?;
    serde_json::from_str(&text).map_err(|e| format!("manifest: {e}"))
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(|e| e.to_string())?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn lock(root: &Path) -> Result<File, String> {
    fs::create_dir_all(root).map_err(|e| format!("create {}: {e}", root.display()))?;
    let path = root.join(".prepare.lock");
    File::create(&path).map_err(|e| format!("create {}: {e}", path.display()))
}
