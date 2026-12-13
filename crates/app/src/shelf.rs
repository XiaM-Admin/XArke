//! The shelf: files and folders collected from anywhere, to copy or move together later.
//!
//! - Items are paths only; nothing is copied until an action runs ("Copy here", "Move here", or
//!   dragging items out of the shelf).
//! - Items that no longer exist stay listed as missing until removed. Existence is rechecked on a
//!   background thread (on activation, after file operations, when the shelf opens).
//! - Items moved out of the shelf leave it once the move is done; copies stay.
//! - Kept across restarts in `%APPDATA%\Xarke\shelf.json`, read and written on background threads
//!   only (like the folder views; see `folder_views.rs` for why it isn't in `settings.json`).
//! - The shelf can hold a password (a salted, iterated SHA-256 hash in the same file). With one,
//!   the items are sealed in every window until it is entered, and every start begins sealed. This
//!   is a UI gate, not encryption: the item paths stay plaintext in the file.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use arke_core::Fs;
use base64::Engine as _;
use gpui::{App, AppContext, Context, Entity, Global, Task};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::folder_views::folder_key;

/// A burst of changes becomes one write.
const SAVE_DELAY: Duration = Duration::from_millis(400);
/// Most items kept; adding past this drops the oldest.
pub(crate) const MAX_ITEMS: usize = 2000;
/// Written into the file so a later format can tell old files apart. 2 added the optional `lock`.
const FILE_VERSION: u32 = 2;
/// Bytes in a password's salt.
const SALT_LEN: usize = 16;
/// Rounds of SHA-256 behind a new password. Kept in the file with the hash, so a saved password
/// keeps the count it was made with; tests use fewer rounds to stay quick.
#[cfg(not(test))]
const ITERATIONS: u32 = 100_000;
#[cfg(test)]
const ITERATIONS: u32 = 1_000;

/// One item on the shelf.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ShelfItem {
    pub(crate) path: PathBuf,
    #[serde(default)]
    pub(crate) is_dir: bool,
    /// Gone from its folder at the last check (not stored)
    #[serde(skip)]
    pub(crate) missing: bool,
}

/// The items themselves, without GPUI or files.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Shelf {
    items: Vec<ShelfItem>,
}

impl Shelf {
    pub(crate) fn items(&self) -> &[ShelfItem] {
        &self.items
    }

    pub(crate) const fn len(&self) -> usize {
        self.items.len()
    }

    pub(crate) const fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    fn position(&self, path: &Path) -> Option<usize> {
        let key = folder_key(path);
        self.items.iter().position(|i| folder_key(&i.path) == key)
    }

    pub(crate) fn contains(&self, path: &Path) -> bool {
        self.position(path).is_some()
    }

    /// Adds items in order, skipping ones already there (same path in any case or spelling).
    /// Returns how many were new. Past [`MAX_ITEMS`] the oldest go.
    pub(crate) fn add(&mut self, paths: impl IntoIterator<Item = (PathBuf, bool)>) -> usize {
        let mut seen: HashSet<String> = self.items.iter().map(|i| folder_key(&i.path)).collect();
        let mut added = 0;
        for (path, is_dir) in paths {
            if seen.insert(folder_key(&path)) {
                self.items.push(ShelfItem {
                    path,
                    is_dir,
                    missing: false,
                });
                added += 1;
            }
        }
        let over = self.items.len().saturating_sub(MAX_ITEMS);
        self.items.drain(..over);
        added
    }

    /// Removes one item. Returns whether it was there.
    pub(crate) fn remove(&mut self, path: &Path) -> bool {
        let Some(ix) = self.position(path) else {
            return false;
        };
        self.items.remove(ix);
        true
    }

    pub(crate) fn clear(&mut self) {
        self.items.clear();
    }

    /// Paths of the items that still exist, for copying or moving.
    pub(crate) fn present(&self) -> Vec<PathBuf> {
        self.items
            .iter()
            .filter(|i| !i.missing)
            .map(|i| i.path.clone())
            .collect()
    }

    /// Applies an existence check: `found` holds `Some(is_dir)` for items that exist. Items in
    /// `moved` (moved out of the shelf) that are gone now leave it. Returns whether anything
    /// changed that is stored in the file.
    fn apply_check(&mut self, found: &[(PathBuf, Option<bool>)], moved: &HashSet<String>) -> bool {
        let mut stored_changed = false;
        for (path, state) in found {
            let Some(ix) = self.position(path) else {
                continue;
            };
            match state {
                None if moved.contains(&folder_key(path)) => {
                    self.items.remove(ix);
                    stored_changed = true;
                }
                None => self.items[ix].missing = true,
                Some(is_dir) => {
                    let item = &mut self.items[ix];
                    item.missing = false;
                    stored_changed |= item.is_dir != *is_dir;
                    item.is_dir = *is_dir;
                }
            }
        }
        stored_changed
    }
}

/// The shelf's password: the salt it was hashed with, the hash, and the iterations used. Saved in
/// the file next to the items; the password itself is never kept anywhere.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct LockConfig {
    /// Base64 of the salt bytes.
    salt: String,
    /// Base64 of the hash bytes.
    hash: String,
    /// Rounds of SHA-256 the hash took; stored so a saved password keeps its own count.
    iterations: u32,
}

fn to_base64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn from_base64(text: &str) -> Option<Vec<u8>> {
    base64::engine::general_purpose::STANDARD.decode(text).ok()
}

/// SHA-256 applied `iterations` times over the salt and then the password.
fn hash_password(salt: &[u8], password: &str, iterations: u32) -> Vec<u8> {
    let mut digest = Sha256::new();
    digest.update(salt);
    digest.update(password.as_bytes());
    let mut hash = digest.finalize().to_vec();
    for _ in 1..iterations.max(1) {
        hash = Sha256::digest(&hash).to_vec();
    }
    hash
}

/// A new password's config: fresh salt bytes, the hash, and the iterations used. Falls back to a
/// time-seeded salt if the system's random source refuses (Windows' never does); the shelf is a
/// UI gate over a plaintext file, so a weaker salt beats a panic.
pub(crate) fn make_lock_config(password: &str) -> LockConfig {
    let mut salt = [0; SALT_LEN];
    if getrandom::fill(&mut salt).is_err() {
        let seed = format!("{:?}{}", std::time::SystemTime::now(), std::process::id());
        salt.copy_from_slice(&Sha256::digest(seed.as_bytes())[..SALT_LEN]);
    }
    LockConfig {
        salt: to_base64(&salt),
        hash: to_base64(&hash_password(&salt, password, ITERATIONS)),
        iterations: ITERATIONS,
    }
}

/// Whether `password` is the one `config` was made from. The two hashes are compared without
/// stopping at the first differing byte.
pub(crate) fn verify_lock(config: &LockConfig, password: &str) -> bool {
    let (Some(salt), Some(known)) = (from_base64(&config.salt), from_base64(&config.hash)) else {
        return false;
    };
    let hash = hash_password(&salt, password, config.iterations);
    hash.len() == known.len()
        && hash
            .iter()
            .zip(&known)
            .fold(0u8, |diff, (a, b)| diff | (a ^ b))
            == 0
}

/// Errors reading or writing the shelf file. Logged, never shown.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ShelfError {
    /// The file exists but could not be read.
    #[error("could not read {}: {source}", .path.display())]
    Read {
        /// The file being read.
        path: PathBuf,
        /// Underlying error.
        #[source]
        source: std::io::Error,
    },
    /// The file is not a shelf file.
    #[error("{} is not a shelf file: {source}", .path.display())]
    Parse {
        /// The file being read.
        path: PathBuf,
        /// Underlying error.
        #[source]
        source: serde_json::Error,
    },
    /// The items could not be serialized.
    #[error("could not encode the shelf: {0}")]
    Encode(#[source] serde_json::Error),
    /// The file could not be written.
    #[error("could not write {}: {source}", .path.display())]
    Write {
        /// The file being written.
        path: PathBuf,
        /// Underlying error.
        #[source]
        source: std::io::Error,
    },
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct StoredFile {
    version: u32,
    #[serde(default)]
    items: Vec<ShelfItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lock: Option<LockConfig>,
}

/// What a shelf file holds: the items and, if one was set, the password.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Loaded {
    pub(crate) shelf: Shelf,
    pub(crate) lock: Option<LockConfig>,
}

/// Parses the file; unreadable items (a mangled hand edit) are skipped one by one. A `lock` that
/// cannot be read keeps the shelf sealed with a password nothing matches, rather than opening it:
/// a broken entry is not the same as none.
fn parse(bytes: &[u8], path: &Path) -> Result<Loaded, ShelfError> {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    let value: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|source| ShelfError::Parse {
            path: path.to_path_buf(),
            source,
        })?;
    let items: Vec<ShelfItem> = value
        .get("items")
        .and_then(serde_json::Value::as_array)
        .map_or_default(|list| {
            list.iter()
                .filter_map(|v| serde_json::from_value(v.clone()).ok())
                .collect()
        });
    let mut shelf = Shelf::default();
    shelf.add(items.into_iter().map(|i| (i.path, i.is_dir)));
    let lock = value
        .get("lock")
        .filter(|value| !value.is_null())
        .map(|value| {
            serde_json::from_value(value.clone()).unwrap_or(LockConfig {
                salt: String::new(),
                hash: String::new(),
                iterations: 1,
            })
        });
    Ok(Loaded { shelf, lock })
}

/// Reads the file; a missing file is an empty shelf.
pub(crate) fn load(path: &Path) -> Result<Loaded, ShelfError> {
    match std::fs::read(path) {
        Ok(bytes) => parse(&bytes, path),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Loaded::default()),
        Err(source) => Err(ShelfError::Read {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// Writes through a temporary file and a rename.
fn save(path: &Path, items: Vec<ShelfItem>, lock: Option<LockConfig>) -> Result<(), ShelfError> {
    let write_err = |source| ShelfError::Write {
        path: path.to_path_buf(),
        source,
    };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(write_err)?;
    }
    let file = StoredFile {
        version: FILE_VERSION,
        items,
        lock,
    };
    let json = serde_json::to_vec_pretty(&file).map_err(ShelfError::Encode)?;
    let tmp = path.with_extension("json.tmp");
    arke_core::fs::replace_file(path, &tmp, json).map_err(write_err)
}

/// `%APPDATA%\Xarke\shelf.json`, next to the settings.
pub(crate) fn default_path() -> Option<PathBuf> {
    crate::paths::roaming_file("shelf.json")
}

/// The app-wide shelf, shared by every window and tab.
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent facts: sealed, file read, items edited, password edited"
)]
pub(crate) struct ShelfStore {
    shelf: Shelf,
    /// The password, if one is set. Saved with the items.
    lock: Option<LockConfig>,
    /// The items are hidden until the password is entered. Session only, never saved: a password
    /// means every start begins sealed.
    locked: bool,
    path: Option<PathBuf>,
    /// The file has been read
    loaded: bool,
    /// Cleared or removed before the file arrived: those changes win over the file
    edited: bool,
    /// The password was set or removed before the file arrived: that wins over the file's, while
    /// the file's items still load.
    lock_edited: bool,
    /// Keys of items being moved out; they leave once gone from their old place
    moving: HashSet<String>,
    writer: Option<flume::Sender<(Vec<ShelfItem>, Option<LockConfig>)>>,
    save_task: Option<Task<()>>,
    check_task: Option<Task<()>>,
    /// The last keyboard, mouse or wheel input in an Arke window: the idle auto-lock counts from it.
    last_input: Instant,
    /// How many times the idle auto-lock has sealed the shelf: the sidebar folds its group once
    /// per seal (a manual "Lock now" doesn't count, and leaves the padlock row in sight).
    auto_locks: u64,
    /// When the armed idle auto-lock seals the shelf; `None` while none is armed.
    idle_until: Option<Instant>,
    /// The timer waiting for [`Self::idle_until`]; dropping it cancels the wait.
    idle_task: Option<Task<()>>,
}

struct GlobalShelf(Entity<ShelfStore>);

impl Global for GlobalShelf {}

impl ShelfStore {
    /// Creates the shelf and reads the file in the background. `None` keeps it in memory only
    /// (tests, benchmarks).
    pub(crate) fn init(path: Option<PathBuf>, cx: &mut App) -> Entity<Self> {
        let store = cx.new(|cx| Self {
            shelf: Shelf::default(),
            lock: None,
            locked: false,
            path: path.clone(),
            loaded: path.is_none(),
            edited: false,
            lock_edited: false,
            moving: HashSet::new(),
            writer: None,
            save_task: None,
            check_task: None,
            last_input: cx.background_executor().now(),
            auto_locks: 0,
            idle_until: None,
            idle_task: None,
        });
        cx.set_global(GlobalShelf(store.clone()));
        let Some(path) = path else {
            return store;
        };
        let (tx, rx) = flume::bounded::<Loaded>(1);
        crate::explorer::spawn_thread("shelf-load", move || {
            let loaded = load(&path).unwrap_or_else(|err| {
                log::warn!("{err}");
                Loaded::default()
            });
            let _ = tx.send(loaded);
        });
        let weak = store.downgrade();
        cx.spawn(async move |cx| {
            let loaded = rx.recv_async().await.unwrap_or_default();
            let _ = weak.update(cx, |store, cx| store.finish_loading(loaded, cx));
        })
        .detach();
        store
    }

    /// The app-wide shelf; in memory only if nothing set it up (GPUI tests).
    pub(crate) fn global(cx: &mut App) -> Entity<Self> {
        match cx.try_global::<GlobalShelf>() {
            Some(g) => g.0.clone(),
            None => Self::init(None, cx),
        }
    }

    /// The app-wide shelf if it exists, for read-only use.
    pub(crate) fn global_ref(cx: &App) -> Option<&Self> {
        cx.try_global::<GlobalShelf>().map(|g| g.0.read(cx))
    }

    /// Items added before the file arrived go after the loaded ones; a clear or removal in the
    /// meantime drops the file's items. A password set or removed in the meantime wins over the
    /// file's; a password in the file seals the session from the start.
    fn finish_loading(&mut self, mut loaded: Loaded, cx: &mut Context<Self>) {
        if !self.edited {
            loaded
                .shelf
                .add(self.shelf.items.drain(..).map(|i| (i.path, i.is_dir)));
            self.shelf = loaded.shelf;
        }
        if !self.lock_edited {
            self.lock = loaded.lock;
        }
        self.locked = self.lock.is_some();
        self.loaded = true;
        // Changes made while the file was being read win over it: write them now, so a save
        // started before the read landed never leaves half a shelf on disk.
        if self.edited || self.lock_edited {
            self.schedule_save(cx);
        }
        cx.notify();
    }

    pub(crate) const fn shelf(&self) -> &Shelf {
        &self.shelf
    }

    /// Whether the items are sealed behind the password.
    pub(crate) const fn locked(&self) -> bool {
        self.locked
    }

    /// How many times the idle auto-lock has sealed the shelf: each window folds the shelf's
    /// group when this moves (see `Workspace::fold_shelf_after_auto_lock`).
    pub(crate) const fn auto_lock_serial(&self) -> u64 {
        self.auto_locks
    }

    /// The password's config, to check an entry against.
    pub(crate) const fn lock_config(&self) -> Option<&LockConfig> {
        self.lock.as_ref()
    }

    /// Sets (or replaces) the password. `lock_now` seals the session at once ("set password" and
    /// "lock now"); changing it leaves the session as it is.
    pub(crate) fn set_lock(&mut self, config: LockConfig, lock_now: bool, cx: &mut Context<Self>) {
        self.lock = Some(config);
        if lock_now {
            self.locked = true;
            self.stop_idle();
        }
        self.lock_edited = true;
        self.schedule_save(cx);
        cx.notify();
    }

    /// Forgets the password; the items stay, and the next start is unlocked.
    pub(crate) fn remove_lock(&mut self, cx: &mut Context<Self>) {
        if self.lock.take().is_none() {
            return;
        }
        self.locked = false;
        self.lock_edited = true;
        self.stop_idle();
        self.schedule_save(cx);
        cx.notify();
    }

    /// Seals the session until the password is entered again (it stays saved).
    pub(crate) fn lock(&mut self, cx: &mut Context<Self>) {
        self.stop_idle();
        if self.lock.is_some() && !self.locked {
            self.locked = true;
            cx.notify();
        }
    }

    /// The password was right: shows the items in every window, for this session only.
    pub(crate) fn unlock(&mut self, cx: &mut Context<Self>) {
        if self.locked {
            self.locked = false;
            cx.notify();
        }
    }

    /// Forgot password: the items and the password go, the files they point to stay. Saved at
    /// once, so a restart finds an empty shelf.
    pub(crate) fn reset(&mut self, cx: &mut Context<Self>) {
        self.lock = None;
        self.locked = false;
        self.lock_edited = true;
        self.shelf.clear();
        self.edited = true;
        self.stop_idle();
        self.schedule_save(cx);
        cx.notify();
    }

    /// Keyboard, mouse or wheel input in an Arke window: the idle auto-lock counts from now, so
    /// the armed timer waits longer instead of sealing the shelf early. `idle` is the settings'
    /// delay (`None`: off, as without the setting).
    pub(crate) fn note_input(&mut self, idle: Option<Duration>, cx: &mut Context<Self>) {
        let now = cx.background_executor().now();
        self.last_input = now;
        match (self.idle_until, idle) {
            // Armed: the wait goes on, and its next look sees the new deadline. Arming a fresh
            // timer on every mouse move would be work for nothing.
            (Some(_), Some(idle)) => self.idle_until = Some(now + idle),
            _ => self.arm_idle(idle, cx),
        }
    }

    /// Arms the idle auto-lock, replacing one already waiting: it seals the shelf `idle` after the
    /// last input, while a password is set and the shelf is open. `None`, a sealed shelf and no
    /// password stop it.
    pub(crate) fn arm_idle(&mut self, idle: Option<Duration>, cx: &mut Context<Self>) {
        // Dropping the old timer cancels its wait.
        self.stop_idle();
        let Some(idle) = idle.filter(|_| !self.locked && self.lock.is_some()) else {
            return;
        };
        self.idle_until = Some(self.last_input + idle);
        self.idle_task = Some(cx.spawn(async move |this, cx| {
            loop {
                let now = cx.background_executor().now();
                let Ok(Some(left)) = this.update(cx, |store, _| store.idle_left(now)) else {
                    return;
                };
                cx.background_executor().timer(left).await;
                // Input may have moved the deadline while this timer waited: wait out the rest.
                if !matches!(
                    this.update(cx, |store, cx| store
                        .idle_fired(cx.background_executor().now(), cx)),
                    Ok(false)
                ) {
                    return;
                }
            }
        }));
    }

    /// Stops the idle auto-lock: nothing is armed any more.
    fn stop_idle(&mut self) {
        self.idle_until = None;
        self.idle_task = None;
    }

    /// How long the armed idle auto-lock still waits at `now`; `None`: it is done (sealed, or no
    /// password to seal it with).
    fn idle_left(&self, now: Instant) -> Option<Duration> {
        if self.locked || self.lock.is_none() {
            return None;
        }
        Some(self.idle_until?.saturating_duration_since(now))
    }

    /// The idle auto-lock's timer woke: seals the shelf once the delay is up. Says `false` when
    /// newer input moved the deadline, so the timer waits the rest; `true` ends it.
    fn idle_fired(&mut self, now: Instant, cx: &mut Context<Self>) -> bool {
        let Some(left) = self.idle_left(now) else {
            self.stop_idle();
            return true;
        };
        if !left.is_zero() {
            return false;
        }
        // Exactly like "Lock now", and one thing more: every window folds the shelf's group.
        // Counted before the lock so the notify it sends carries the new serial.
        self.auto_locks = self.auto_locks.wrapping_add(1);
        self.lock(cx);
        true
    }

    /// Whether an idle auto-lock is waiting (the tests' way in: real delays are minutes).
    #[cfg(test)]
    pub(crate) const fn idle_armed_for_test(&self) -> bool {
        self.idle_task.is_some()
    }

    /// When the armed idle auto-lock will seal the shelf, for the tests that move the deadline.
    #[cfg(test)]
    pub(crate) const fn idle_deadline_for_test(&self) -> Option<Instant> {
        self.idle_until
    }

    /// When Arke last saw keyboard, mouse or wheel input (the tests check the input hooks).
    #[cfg(test)]
    pub(crate) const fn last_input_for_test(&self) -> Instant {
        self.last_input
    }

    /// Adds items; returns how many were new. Sealed while locked.
    pub(crate) fn add(
        &mut self,
        paths: impl IntoIterator<Item = (PathBuf, bool)>,
        cx: &mut Context<Self>,
    ) -> usize {
        if self.locked {
            return 0;
        }
        let added = self.shelf.add(paths);
        if added > 0 {
            self.schedule_save(cx);
            cx.notify();
        }
        added
    }

    pub(crate) fn remove(&mut self, path: &Path, cx: &mut Context<Self>) {
        if self.locked {
            return;
        }
        if self.shelf.remove(path) {
            self.edited = true;
            self.schedule_save(cx);
            cx.notify();
        }
    }

    pub(crate) fn clear(&mut self, cx: &mut Context<Self>) {
        if self.locked {
            return;
        }
        if !self.shelf.is_empty() {
            self.shelf.clear();
            self.edited = true;
            self.schedule_save(cx);
            cx.notify();
        }
    }

    /// These items are being moved somewhere; once the move is done (and they're gone from the
    /// old place) they leave the shelf.
    pub(crate) fn note_moving(&mut self, paths: &[PathBuf]) {
        self.moving.extend(
            paths
                .iter()
                .filter(|p| self.shelf.contains(p))
                .map(|p| folder_key(p)),
        );
    }

    /// Checks on a background thread which items still exist.
    pub(crate) fn recheck(&mut self, fs: Arc<dyn Fs>, cx: &mut Context<Self>) {
        if self.shelf.is_empty() {
            self.moving.clear();
            return;
        }
        let paths: Vec<PathBuf> = self.shelf.items.iter().map(|i| i.path.clone()).collect();
        let (tx, rx) = flume::bounded(1);
        crate::explorer::spawn_thread("shelf-check", move || {
            let found: Vec<(PathBuf, Option<bool>)> = paths
                .into_iter()
                .map(|p| {
                    let state = fs.stat(&p).ok().map(|e| e.is_dir_like());
                    (p, state)
                })
                .collect();
            let _ = tx.send(found);
        });
        self.check_task = Some(cx.spawn(async move |this, cx| {
            let Ok(found) = rx.recv_async().await else {
                return;
            };
            let _ = this.update(cx, |store, cx| {
                let moving = store.moving.clone();
                // A check can land while a move is still running: only moves whose items are gone
                // are done; the rest stay pending for a later check.
                store.moving.retain(|key| {
                    found
                        .iter()
                        .any(|(p, state)| state.is_some() && folder_key(p) == *key)
                });
                let before = store.shelf.clone();
                if store.shelf.apply_check(&found, &moving) {
                    store.edited = true;
                    store.schedule_save(cx);
                }
                if store.shelf != before {
                    cx.notify();
                }
            });
        }));
    }

    fn schedule_save(&mut self, cx: &mut Context<Self>) {
        // Before the file is read, writing would replace it with whatever is in memory and lose
        // the items it holds; `finish_loading` saves instead once the merge has happened.
        if self.path.is_none() || !self.loaded {
            return;
        }
        self.save_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_DELAY).await;
            let _ = this.update(cx, |store, _| store.send_to_writer());
        }));
    }

    fn send_to_writer(&mut self) {
        let Some(path) = self.path.clone() else {
            return;
        };
        // The items and the password go together: one payload, so a save never pairs the new
        // password with the old items (or the other way round).
        let payload = (self.shelf.items.clone(), self.lock.clone());
        let writer = self.writer.get_or_insert_with(|| {
            let (tx, rx) = flume::unbounded::<(Vec<ShelfItem>, Option<LockConfig>)>();
            crate::explorer::spawn_thread("shelf-save", move || {
                while let Ok(mut payload) = rx.recv() {
                    while let Ok(newer) = rx.try_recv() {
                        payload = newer;
                    }
                    if let Err(err) = save(&path, payload.0, payload.1) {
                        log::warn!("{err}");
                    }
                }
            });
            tx
        });
        if writer.send(payload).is_err() {
            self.writer = None;
        }
    }

    /// Starts a session from a file's bytes, as [`ShelfStore::init`] does once the background
    /// read lands (the tests' locked start; the real file is read off the UI thread).
    #[cfg(test)]
    pub(crate) fn load_for_test(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        let loaded = parse(bytes, Path::new("shelf.json")).unwrap_or_default();
        self.finish_loading(loaded, cx);
    }

    /// The items and the password as the file writes them, for a test that starts over from them.
    #[cfg(test)]
    pub(crate) fn bytes_for_test(&self) -> Vec<u8> {
        let file = StoredFile {
            version: FILE_VERSION,
            items: self.shelf.items.clone(),
            lock: self.lock.clone(),
        };
        serde_json::to_vec(&file).unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    #[test]
    fn adds_once_in_order() {
        let mut shelf = Shelf::default();
        assert_eq!(
            shelf.add([(p(r"C:\a\x.txt"), false), (p(r"D:\b"), true)]),
            2
        );
        // Same path in another case or with a trailing separator: not added again.
        assert_eq!(
            shelf.add([
                (p(r"c:\A\X.TXT"), false),
                (p(r"D:\b\"), true),
                (p(r"E:\c"), false)
            ]),
            1
        );
        let paths: Vec<_> = shelf.items().iter().map(|i| i.path.clone()).collect();
        assert_eq!(paths, [p(r"C:\a\x.txt"), p(r"D:\b"), p(r"E:\c")]);
        assert!(shelf.remove(Path::new(r"C:\A\x.txt")));
        assert!(!shelf.remove(Path::new(r"C:\a\x.txt")));
        assert_eq!(shelf.len(), 2);
        shelf.clear();
        assert!(shelf.is_empty());
    }

    #[test]
    fn keeps_at_most_the_newest_items() {
        let mut shelf = Shelf::default();
        shelf.add((0..MAX_ITEMS + 5).map(|n| (p(&format!(r"C:\f{n}")), false)));
        assert_eq!(shelf.len(), MAX_ITEMS);
        assert_eq!(shelf.items()[0].path, p(r"C:\f5"));
    }

    #[test]
    fn missing_items_stay_unless_moved_away() {
        let mut shelf = Shelf::default();
        shelf.add([
            (p(r"C:\kept"), false),
            (p(r"C:\gone"), false),
            (p(r"C:\moved"), false),
            (p(r"C:\now_dir"), false),
        ]);
        let moved: HashSet<String> = [folder_key(Path::new(r"C:\moved"))].into();
        let changed = shelf.apply_check(
            &[
                (p(r"C:\kept"), Some(false)),
                (p(r"C:\gone"), None),
                (p(r"C:\moved"), None),
                (p(r"C:\now_dir"), Some(true)),
            ],
            &moved,
        );
        assert!(changed);
        let state: Vec<_> = shelf
            .items()
            .iter()
            .map(|i| (i.path.clone(), i.missing, i.is_dir))
            .collect();
        assert_eq!(
            state,
            [
                (p(r"C:\kept"), false, false),
                (p(r"C:\gone"), true, false),
                (p(r"C:\now_dir"), false, true),
            ]
        );
        assert_eq!(shelf.present(), [p(r"C:\kept"), p(r"C:\now_dir")]);
        // Back again: no longer missing.
        shelf.apply_check(&[(p(r"C:\gone"), Some(false))], &HashSet::new());
        assert!(!shelf.items()[1].missing);
    }

    #[test]
    fn file_round_trip_skips_bad_items() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let dir = tmp_dir.path().to_path_buf();
        let file = dir.join("shelf.json");
        let mut shelf = Shelf::default();
        shelf.add([(p(r"C:\a b\c.txt"), false), (p(r"\\nas\share\d"), true)]);
        save(&file, shelf.items().to_vec(), None).unwrap();
        assert_eq!(load(&file).unwrap().shelf, shelf);
        std::fs::write(
            &file,
            br#"{"version":1,"items":[{"path":"C:\\ok"},{"nope":1},{"path":"C:\\ok"}]}"#,
        )
        .unwrap();
        let loaded = load(&file).unwrap();
        assert_eq!(loaded.shelf.len(), 1, "bad and repeated items are skipped");
        assert!(!loaded.shelf.items()[0].is_dir);
        assert!(loaded.lock.is_none(), "an old file has no password");
        assert!(load(&dir.join("absent.json")).unwrap().shelf.is_empty());
    }

    #[test]
    fn a_password_only_matches_itself() {
        let config = make_lock_config("s3cret");
        assert!(verify_lock(&config, "s3cret"));
        assert!(!verify_lock(&config, "S3cret"));
        assert!(!verify_lock(&config, "s3cret "));
        assert!(!verify_lock(&config, ""));
        // A fresh salt every time: the same password doesn't hash the same twice.
        let again = make_lock_config("s3cret");
        assert_ne!(again.salt, config.salt);
        assert_ne!(again.hash, config.hash);
        assert_eq!(again.iterations, config.iterations);
    }

    #[test]
    fn a_broken_lock_keeps_the_shelf_sealed() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let file = tmp_dir.path().join("shelf.json");
        std::fs::write(&file, br#"{"version":2,"items":[],"lock":{"salt":1}}"#).unwrap();
        let loaded = load(&file).unwrap();
        let config = loaded.lock.as_ref().expect("a lock key still locks");
        assert!(!verify_lock(config, ""));
        assert!(!verify_lock(config, "anything"));
    }

    #[test]
    fn the_file_never_holds_the_password() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let file = tmp_dir.path().join("shelf.json");
        let config = make_lock_config("hunter2");
        save(&file, Vec::new(), Some(config.clone())).unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(!text.contains("hunter2"));
        assert!(text.contains("\"lock\""));
        assert!(text.contains("\"salt\""));
        assert!(text.contains("\"iterations\""));
        assert_eq!(load(&file).unwrap().lock, Some(config));
    }

    #[test]
    fn a_new_password_replaces_the_old_one_and_removing_it_keeps_the_items() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let file = tmp_dir.path().join("shelf.json");
        let item = ShelfItem {
            path: p(r"C:\kept.txt"),
            is_dir: false,
            missing: false,
        };
        save(&file, vec![item.clone()], Some(make_lock_config("old"))).unwrap();
        save(&file, vec![item.clone()], Some(make_lock_config("new"))).unwrap();
        let config = load(&file).unwrap().lock.expect("a password is saved");
        assert!(verify_lock(&config, "new"));
        assert!(!verify_lock(&config, "old"), "the old one stops working");

        // Removed: the next start has no lock and still has the items.
        save(&file, vec![item], None).unwrap();
        let loaded = load(&file).unwrap();
        assert!(loaded.lock.is_none());
        assert_eq!(loaded.shelf.len(), 1);
    }
}
