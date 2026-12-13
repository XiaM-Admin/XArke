//! Where Arke keeps its files: the one place that reads `%APPDATA%`, `%LOCALAPPDATA%` and
//! `%TEMP%` and adds the `Xarke` folder.
//!
//! - **Roaming** (`%APPDATA%\Xarke`): what the user would want on another PC: settings, saved
//!   workspaces, the shelf, folder views, search history, trusted host keys.
//! - **Local** (`%LOCALAPPDATA%\Xarke`): what Arke rebuilds or that belongs to this PC: the log,
//!   the search index cache, thumbnails, downloaded updates, recycle bin usage records.
//! - **Temp** (`%TEMP%\Xarke`): downloads from remote places.
//!
//! The variables are read on every call, never cached, so a process started with `APPDATA` and
//! `LOCALAPPDATA` pointing at a temp profile (the live checks and the crash log test do this)
//! keeps all of its files there. Every function gives `None` when the variable isn't set, and
//! does no file system access (string work only), so it is safe to call from any thread.
//! Callers that must stay out of the real profile in tests (`cfg!(test)`) check that themselves.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::brand;

/// The folder name under each root.
pub(crate) const APP_DIR: &str = brand::DIR;

/// Notes from [`migrate_legacy_profile`], logged once the crash log is open.
static MIGRATION_NOTES: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// `%APPDATA%` itself (the roaming profile), for what lives outside Arke's folder, like the
/// Start menu shortcuts.
pub(crate) fn roaming_root() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(PathBuf::from)
}

/// `%LOCALAPPDATA%` itself, for what lives outside Arke's folder, like other programs'
/// install folders.
pub(crate) fn local_root() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
}

/// `%APPDATA%\Xarke`.
pub(crate) fn roaming_dir() -> Option<PathBuf> {
    roaming_root().map(|root| root.join(APP_DIR))
}

/// `%LOCALAPPDATA%\Xarke`.
pub(crate) fn local_dir() -> Option<PathBuf> {
    local_root().map(|root| root.join(APP_DIR))
}

/// `%APPDATA%\Xarke\<name>`: a file next to the settings.
pub(crate) fn roaming_file(name: &str) -> Option<PathBuf> {
    roaming_dir().map(|dir| dir.join(name))
}

/// `%LOCALAPPDATA%\Xarke\<name>`.
pub(crate) fn local_file(name: &str) -> Option<PathBuf> {
    local_dir().map(|dir| dir.join(name))
}

/// `%APPDATA%\Xarke\settings.json`.
pub(crate) fn settings_file() -> Option<PathBuf> {
    roaming_file("settings.json")
}

/// `%APPDATA%\Xarke\known_hosts`: the SFTP host keys the user trusted.
pub(crate) fn known_hosts_file() -> Option<PathBuf> {
    roaming_file("known_hosts")
}

/// `%LOCALAPPDATA%\Xarke\xarke.log`.
pub(crate) fn log_file() -> Option<PathBuf> {
    local_file("xarke.log")
}

/// `%LOCALAPPDATA%\Xarke\index.bin`: the search index kept between runs.
pub(crate) fn index_cache_file() -> Option<PathBuf> {
    local_file("index.bin")
}

/// `%LOCALAPPDATA%\Xarke\menu-icons.bin`: the pinned menu commands' pictures.
pub(crate) fn menu_icons_file() -> Option<PathBuf> {
    local_file("menu-icons.bin")
}

/// `%LOCALAPPDATA%\Xarke\thumbs`: the thumbnail disk cache.
pub(crate) fn thumbs_dir() -> Option<PathBuf> {
    local_file("thumbs")
}

/// `%LOCALAPPDATA%\Xarke\network-dirs`: last complete network directory listings.
pub(crate) fn network_dirs_dir() -> Option<PathBuf> {
    local_file("network-dirs")
}

/// `%LOCALAPPDATA%\Xarke\updates`: downloaded updates.
pub(crate) fn updates_dir() -> Option<PathBuf> {
    local_file("updates")
}

/// `%LOCALAPPDATA%\Xarke\bin-usage`: the recycle bin usage records.
pub(crate) fn bin_usage_dir() -> Option<PathBuf> {
    local_file("bin-usage")
}

/// `%TEMP%\Xarke\remote`: where remote files are downloaded to. Always has a value (the temp
/// folder falls back to the Windows folder).
pub(crate) fn remote_cache_dir() -> PathBuf {
    std::env::temp_dir().join(APP_DIR).join("remote")
}

/// Moves `%APPDATA%\Xarke` and `%LOCALAPPDATA%\Xarke` to their `Xarke` names once. Must run before
/// the crash log, settings or the single-instance pipe: those all resolve through [`APP_DIR`].
///
/// A rename keeps everything. When it fails (a handle still open, a roaming profile on another
/// volume), the roaming folder is copied because it holds the settings; the local folder is left
/// behind because its index, thumbnails and packs rebuild themselves. Notes are kept for the
/// caller to log after `crashlog::init`.
pub(crate) fn migrate_legacy_profile() {
    let mut notes = Vec::new();
    if let Some(root) = roaming_root() {
        migrate_dir(&root, true, &mut notes);
    }
    if let Some(root) = local_root() {
        migrate_dir(&root, false, &mut notes);
    }
    if let Some(dir) = local_dir() {
        rename_log(&dir, &mut notes);
    }
    if let Ok(mut pending) = MIGRATION_NOTES.lock() {
        pending.extend(notes);
    }
}

/// Takes the notes [`migrate_legacy_profile`] left, for one log line each.
pub(crate) fn take_migration_notes() -> Vec<String> {
    MIGRATION_NOTES
        .lock()
        .map(|mut notes| std::mem::take(&mut *notes))
        .unwrap_or_default()
}

fn migrate_dir(root: &Path, copy_fallback: bool, notes: &mut Vec<String>) {
    let old = root.join(brand::LEGACY_DIR);
    let new = root.join(APP_DIR);
    if new.exists() || !old.is_dir() {
        return;
    }
    match std::fs::rename(&old, &new) {
        Ok(()) => notes.push(format!("moved {} to {}", old.display(), new.display())),
        Err(error) if copy_fallback => match copy_tree(&old, &new) {
            Ok(()) => notes.push(format!(
                "copied {} to {} after the move failed: {error}",
                old.display(),
                new.display()
            )),
            Err(copy) => {
                let _ = std::fs::remove_dir_all(&new);
                notes.push(format!(
                    "could not move {} ({error}) or copy it ({copy})",
                    old.display()
                ));
            }
        },
        Err(error) => notes.push(format!("could not move {}: {error}", old.display())),
    }
}

fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let target = to.join(entry.file_name());
        if kind.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else if kind.is_file() {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

fn rename_log(dir: &Path, notes: &mut Vec<String>) {
    let old = dir.join("arke.log");
    let new = dir.join("xarke.log");
    if new.exists() || !old.is_file() {
        return;
    }
    match std::fs::rename(&old, &new) {
        Ok(()) => notes.push(format!("renamed {} to {}", old.display(), new.display())),
        Err(error) => notes.push(format!("could not rename {}: {error}", old.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The files sit under the right root, with the names other code and the uninstaller know.
    /// Nothing is written, and the assertions hold for any value of the variables, so no test
    /// changes the process's environment.
    #[test]
    fn files_sit_under_their_roots() {
        if let Some(dir) = roaming_dir() {
            assert_eq!(dir.file_name().and_then(|n| n.to_str()), Some(APP_DIR));
            assert_eq!(settings_file(), Some(dir.join("settings.json")));
            assert_eq!(known_hosts_file(), Some(dir.join("known_hosts")));
            assert_eq!(roaming_file("shelf.json"), Some(dir.join("shelf.json")));
        } else {
            assert_eq!(settings_file(), None);
        }
        if let Some(dir) = local_dir() {
            assert_eq!(log_file(), Some(dir.join("xarke.log")));
            assert_eq!(index_cache_file(), Some(dir.join("index.bin")));
            assert_eq!(menu_icons_file(), Some(dir.join("menu-icons.bin")));
            assert_eq!(thumbs_dir(), Some(dir.join("thumbs")));
            assert_eq!(network_dirs_dir(), Some(dir.join("network-dirs")));
            assert_eq!(updates_dir(), Some(dir.join("updates")));
            assert_eq!(bin_usage_dir(), Some(dir.join("bin-usage")));
        } else {
            assert_eq!(log_file(), None);
        }
    }

    #[test]
    fn remote_downloads_go_to_the_temp_folder() {
        assert!(remote_cache_dir().ends_with(r"Xarke\remote"));
    }

    #[test]
    fn the_legacy_profile_folder_moves_as_a_whole() {
        let root = tempfile::tempdir().unwrap();
        let old = root.path().join(brand::LEGACY_DIR);
        std::fs::create_dir_all(old.join("nested")).unwrap();
        std::fs::write(old.join("settings.json"), b"{}").unwrap();
        std::fs::write(old.join("nested").join("shelf.json"), b"[]").unwrap();

        let mut notes = Vec::new();
        migrate_dir(root.path(), true, &mut notes);
        let new = root.path().join(APP_DIR);
        assert_eq!(
            std::fs::read(new.join("settings.json")).unwrap(),
            b"{}".to_vec()
        );
        assert_eq!(
            std::fs::read(new.join("nested").join("shelf.json")).unwrap(),
            b"[]".to_vec()
        );
        assert!(!old.exists());
        assert!(notes.iter().any(|note| note.contains("moved")));
    }

    #[test]
    fn an_existing_new_profile_is_never_replaced() {
        let root = tempfile::tempdir().unwrap();
        let old = root.path().join(brand::LEGACY_DIR);
        let new = root.path().join(APP_DIR);
        std::fs::create_dir_all(&old).unwrap();
        std::fs::create_dir_all(&new).unwrap();
        std::fs::write(old.join("settings.json"), b"old").unwrap();
        std::fs::write(new.join("settings.json"), b"new").unwrap();

        let mut notes = Vec::new();
        migrate_dir(root.path(), true, &mut notes);
        assert_eq!(
            std::fs::read(new.join("settings.json")).unwrap(),
            b"new".to_vec()
        );
        assert!(old.join("settings.json").is_file());
        assert!(notes.is_empty());
    }

    #[test]
    fn the_legacy_log_is_renamed_next_to_the_new_one() {
        let root = tempfile::tempdir().unwrap();
        let old = root.path().join("arke.log");
        std::fs::write(&old, b"log").unwrap();

        let mut notes = Vec::new();
        rename_log(root.path(), &mut notes);
        assert_eq!(
            std::fs::read(root.path().join("xarke.log")).unwrap(),
            b"log".to_vec()
        );
        assert!(!old.exists());
        assert!(notes.iter().any(|note| note.contains("renamed")));
    }
}
