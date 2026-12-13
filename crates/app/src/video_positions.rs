//! Where each video was last stopped, so Quick Look can go on from there instead of from the start.
//!
//! Local only: `%APPDATA%\Xarke\video_positions.json`, next to the settings but not inside them (it
//! holds this computer's paths, so it stays out of settings export and backups). At most
//! [`MAX_ITEMS`] videos, the least recently stopped forgotten first. A video barely started or
//! finished isn't worth going back to, and isn't kept.
//!
//! Like `search_history.rs` and `folder_views.rs`, the file is only read and written on background
//! threads: read at startup, written a moment after a change.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use gpui::{App, AppContext, Context, Entity, Global, Task};
use serde::{Deserialize, Serialize};

/// A burst of stops (stepping down a list) becomes one write.
const SAVE_DELAY: Duration = Duration::from_secs(2);
/// Written into the file so a later format can tell old files apart.
const FILE_VERSION: u32 = 1;
/// Videos remembered at most; the ones stopped longest ago go first.
const MAX_ITEMS: usize = 500;
/// A video stopped before this is one that was only opened, not watched: it starts over.
pub(crate) const RESUME_MIN_MS: u64 = 3_000;

/// Errors reading or writing the positions file. Logged, never shown: losing it only means a
/// video starts from the beginning.
#[derive(Debug, thiserror::Error)]
pub(crate) enum PositionsError {
    /// The file exists but could not be read.
    #[error("could not read {}: {source}", .path.display())]
    Read {
        /// The file being read.
        path: PathBuf,
        /// Underlying error.
        #[source]
        source: std::io::Error,
    },
    /// The file is not a positions file.
    #[error("{} is not a video positions file: {source}", .path.display())]
    Parse {
        /// The file being read.
        path: PathBuf,
        /// Underlying error.
        #[source]
        source: serde_json::Error,
    },
    /// The positions could not be serialized.
    #[error("could not encode the video positions: {0}")]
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

/// One video's last stopping point.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Stored {
    /// Unix seconds of the last write; the oldest go first when the table is full.
    last: u64,
    position_ms: u64,
}

/// What lands in the file. `Default` carries [`FILE_VERSION`], so a file built in memory and
/// saved is one `parse` reads back.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct StoredFile {
    version: u32,
    /// By [`key`].
    #[serde(default)]
    positions: BTreeMap<String, Stored>,
}

impl Default for StoredFile {
    fn default() -> Self {
        Self {
            version: FILE_VERSION,
            positions: BTreeMap::new(),
        }
    }
}

/// The key a video is remembered under: its absolute path, case-folded (Windows paths are
/// case-insensitive), separators as they are. A renamed or moved file is a new video. `None` for
/// a path that isn't one on this computer or a share: a server file isn't played, and a relative
/// one means nothing tomorrow.
pub(crate) fn key(path: &Path) -> Option<String> {
    if !path.is_absolute() || arke_core::remote::is_remote(path) {
        return None;
    }
    Some(path.to_string_lossy().to_lowercase())
}

/// Unix seconds now.
fn now() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn parse(bytes: &[u8], path: &Path) -> Result<StoredFile, PositionsError> {
    // Editors may add a byte order mark when saving UTF-8; serde_json rejects it.
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let file: StoredFile =
        serde_json::from_slice(bytes).map_err(|source| PositionsError::Parse {
            path: path.to_path_buf(),
            source,
        })?;
    // A file from another version of the format isn't this one's to read; the next save replaces it.
    Ok(if file.version == FILE_VERSION {
        file
    } else {
        StoredFile::default()
    })
}

/// Reads the file; a missing file is no positions (first run).
fn load(path: &Path) -> Result<StoredFile, PositionsError> {
    match std::fs::read(path) {
        Ok(bytes) => parse(&bytes, path),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(StoredFile::default()),
        Err(source) => Err(PositionsError::Read {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// Writes through a temporary file and a rename, so a crash halfway never leaves a broken file.
fn save(path: &Path, file: &StoredFile) -> Result<(), PositionsError> {
    let write_err = |source| PositionsError::Write {
        path: path.to_path_buf(),
        source,
    };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(write_err)?;
    }
    let json = serde_json::to_vec_pretty(file).map_err(PositionsError::Encode)?;
    let tmp = path.with_extension("json.tmp");
    arke_core::fs::replace_file(path, &tmp, json).map_err(write_err)
}

/// `%APPDATA%\Xarke\video_positions.json`, next to the settings (string work only).
pub(crate) fn default_path() -> Option<PathBuf> {
    crate::paths::roaming_file("video_positions.json")
}

/// Remembers where `path` stopped in `file`: a video barely started or finished is forgotten
/// instead, so it starts over next time. The last 5% counts as finished: few stop exactly at the
/// end.
fn apply(
    file: &mut StoredFile,
    path: &Path,
    position_ms: u64,
    duration_ms: Option<u64>,
    ended: bool,
    now: u64,
) {
    let Some(key) = key(path) else {
        return;
    };
    let finished = ended || duration_ms.is_some_and(|d| position_ms >= d * 95 / 100);
    if position_ms < RESUME_MIN_MS || finished {
        file.positions.remove(&key);
    } else {
        file.positions.insert(
            key,
            Stored {
                last: now,
                position_ms,
            },
        );
    }
}

/// The app-wide positions. Explorers record into them and read them when a video opens.
pub(crate) struct VideoPositions {
    file: StoredFile,
    /// The file has been read (always true without a file). Nothing is written before: that would
    /// replace what's there with only this session's stops.
    loaded: bool,
    path: Option<PathBuf>,
    writer: Option<flume::Sender<StoredFile>>,
    save_task: Option<Task<()>>,
}

struct GlobalPositions(Entity<VideoPositions>);

impl Global for GlobalPositions {}

impl VideoPositions {
    /// Creates the app-wide positions and reads the file in the background. `path` is `None` to
    /// keep them in memory only (tests, benchmarks).
    pub(crate) fn init(path: Option<PathBuf>, cx: &mut App) -> Entity<Self> {
        let store = cx.new(|_| Self {
            file: StoredFile::default(),
            loaded: path.is_none(),
            path: path.clone(),
            writer: None,
            save_task: None,
        });
        cx.set_global(GlobalPositions(store.clone()));
        let Some(path) = path else {
            return store;
        };
        let (tx, rx) = flume::bounded::<StoredFile>(1);
        let spawned = std::thread::Builder::new()
            .name("video-positions-load".into())
            .spawn(move || {
                let file = load(&path).unwrap_or_else(|err| {
                    // The broken file stays for the user to look at; the next save replaces it.
                    log::warn!("{err}");
                    StoredFile::default()
                });
                let _ = tx.send(file);
            });
        if spawned.is_err() {
            store.update(cx, |store, _| store.finish_loading(StoredFile::default()));
            return store;
        }
        let weak = store.downgrade();
        cx.spawn(async move |cx| {
            let file = rx.recv_async().await.unwrap_or_default();
            let _ = weak.update(cx, |store, _| store.finish_loading(file));
        })
        .detach();
        store
    }

    fn finish_loading(&mut self, file: StoredFile) {
        // What this session stopped before the file arrived is newer than the file's take on it.
        let session = std::mem::take(&mut self.file.positions);
        self.file = file;
        self.file.positions.extend(session);
        self.loaded = true;
    }

    /// The app-wide positions; created in memory only if nothing set them up (GPUI tests).
    pub(crate) fn global(cx: &mut App) -> Entity<Self> {
        match cx.try_global::<GlobalPositions>() {
            Some(g) => g.0.clone(),
            None => Self::init(None, cx),
        }
    }

    /// Where to resume `path`, if it was left somewhere worth going back to. `None` while the
    /// file is still being read: better from the start than from a guess.
    pub(crate) fn resume_at(path: &Path, cx: &App) -> Option<u64> {
        let store = cx.try_global::<GlobalPositions>()?;
        let store = store.0.read(cx);
        if !store.loaded {
            return None;
        }
        let stored = store.file.positions.get(&key(path)?)?;
        (stored.position_ms >= RESUME_MIN_MS).then_some(stored.position_ms)
    }

    /// Remembers where `path` stopped, given how long it is; a video barely started or finished
    /// is forgotten instead, so it starts over next time.
    pub(crate) fn record(
        path: &Path,
        position_ms: u64,
        duration_ms: Option<u64>,
        ended: bool,
        cx: &mut App,
    ) {
        if key(path).is_none() {
            return;
        }
        Self::global(cx).update(cx, |store, cx| {
            apply(
                &mut store.file,
                path,
                position_ms,
                duration_ms,
                ended,
                now(),
            );
            store.trim();
            store.schedule_save(cx);
        });
    }

    /// Down to [`MAX_ITEMS`], the ones stopped longest ago first.
    fn trim(&mut self) {
        while self.file.positions.len() > MAX_ITEMS {
            let oldest = self
                .file
                .positions
                .iter()
                .min_by_key(|(_, stored)| stored.last)
                .map(|(key, _)| key.clone());
            let Some(oldest) = oldest else {
                return;
            };
            self.file.positions.remove(&oldest);
        }
    }

    fn schedule_save(&mut self, cx: &mut Context<Self>) {
        if self.path.is_none() {
            return;
        }
        // A newer change replaces the save that hasn't happened yet.
        self.save_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_DELAY).await;
            let _ = this.update(cx, |store, _| store.send_to_writer());
        }));
    }

    fn send_to_writer(&mut self) {
        let Some(path) = self.path.clone() else {
            return;
        };
        // Not before the file was read: that would overwrite it with only this session's stops.
        if !self.loaded {
            return;
        }
        let file = self.file.clone();
        let writer = self.writer.get_or_insert_with(|| {
            let (tx, rx) = flume::unbounded::<StoredFile>();
            // One thread writes in order, so an older snapshot never lands after a newer one.
            crate::explorer::spawn_thread("video-positions-save", move || {
                while let Ok(mut file) = rx.recv() {
                    while let Ok(newer) = rx.try_recv() {
                        file = newer;
                    }
                    if let Err(err) = save(&path, &file) {
                        log::warn!("{err}");
                    }
                }
            });
            tx
        });
        if writer.send(file).is_err() {
            self.writer = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(last: u64, position_ms: u64) -> Stored {
        Stored { last, position_ms }
    }

    #[test]
    fn key_folds_case_and_refuses_remote() {
        assert_eq!(key(Path::new(r"C:\A\b.MP4")), Some(r"c:\a\b.mp4".into()));
        assert_eq!(
            key(Path::new(r"\\nas\share\Clip.mp4")),
            Some(r"\\nas\share\clip.mp4".into()),
            "a share is played, so it's remembered"
        );
        assert_eq!(key(Path::new("clip.mp4")), None, "relative");
        assert_eq!(
            key(Path::new("mtp://phone/DCIM/a.mp4")),
            None,
            "a server file"
        );
        assert_eq!(key(Path::new("")), None);
    }

    /// Barely started, or finished: not worth going back to, and a position remembered before is
    /// dropped so the video starts over.
    #[test]
    fn barely_started_and_finished_are_forgotten() {
        #[derive(Clone)]
        struct Case {
            position_ms: u64,
            duration_ms: Option<u64>,
            ended: bool,
            kept: bool,
        }
        let cases = [
            Case {
                position_ms: 2_999,
                duration_ms: Some(600_000),
                ended: false,
                kept: false,
            },
            Case {
                position_ms: 3_000,
                duration_ms: Some(600_000),
                ended: false,
                kept: true,
            },
            Case {
                position_ms: 570_000,
                duration_ms: Some(600_000),
                ended: false,
                kept: false,
            },
            Case {
                position_ms: 569_999,
                duration_ms: Some(600_000),
                ended: false,
                kept: true,
            },
            Case {
                position_ms: 100_000,
                duration_ms: Some(600_000),
                ended: true,
                kept: false,
            },
            // No length known: the position stands on its own.
            Case {
                position_ms: 60_000,
                duration_ms: None,
                ended: false,
                kept: true,
            },
        ];
        let path = Path::new(r"C:\clips\clip.mp4");
        for case in &cases {
            let mut file = StoredFile::default();
            // A position is there from before; a forgotten stop must drop it too.
            file.positions.insert(key(path).unwrap(), at(1, 123_000));
            apply(
                &mut file,
                path,
                case.position_ms,
                case.duration_ms,
                case.ended,
                10,
            );
            let kept = file.positions.get(&key(path).unwrap()).cloned();
            assert_eq!(
                kept.is_some(),
                case.kept,
                "at {} of {:?} ended={}: {kept:?}",
                case.position_ms,
                case.duration_ms,
                case.ended
            );
            if let Some(kept) = &kept {
                assert_eq!(kept.position_ms, case.position_ms);
                assert_eq!(kept.last, 10, "stamped with the stop's time");
            }
        }
    }

    /// The oldest 50 of 550 go, in order of when they were stopped.
    #[test]
    fn the_oldest_go_first_when_full() {
        let mut file = StoredFile::default();
        for i in 0..(MAX_ITEMS as u64 + 50) {
            let path = PathBuf::from(format!(r"C:\clips\{i}.mp4"));
            file.positions.insert(key(&path).unwrap(), at(i, 60_000));
        }
        assert_eq!(file.positions.len(), MAX_ITEMS + 50);
        let mut store = VideoPositions {
            file,
            loaded: true,
            path: None,
            writer: None,
            save_task: None,
        };
        store.trim();
        let positions = &store.file.positions;
        assert_eq!(positions.len(), MAX_ITEMS);
        assert!(
            positions.contains_key(&key(Path::new(r"C:\clips\549.mp4")).unwrap()),
            "the newest stay"
        );
        assert!(
            !positions.contains_key(&key(Path::new(r"C:\clips\0.mp4")).unwrap()),
            "the oldest go"
        );
        assert!(
            !positions.contains_key(&key(Path::new(r"C:\clips\49.mp4")).unwrap()),
            "exactly the 50 oldest"
        );
        assert!(
            positions.contains_key(&key(Path::new(r"C:\clips\50.mp4")).unwrap()),
            "and no more"
        );
    }

    #[test]
    fn file_round_trips_and_survives_bad_input() {
        let mut file = StoredFile::default();
        file.positions
            .insert(r"c:\a.mp4".into(), at(1_700_000_000, 185_000));
        let json = serde_json::to_vec(&file).unwrap();
        assert_eq!(parse(&json, Path::new("p.json")).unwrap(), file);
        // A byte order mark is fine; a position that isn't one is skipped; a missing table is empty.
        let mut bom = vec![0xEF, 0xBB, 0xBF];
        bom.extend_from_slice(&json);
        assert_eq!(parse(&bom, Path::new("p.json")).unwrap(), file);
        assert_eq!(
            parse(b"{\"version\":1}", Path::new("p.json")).unwrap(),
            StoredFile::default(),
            "no table yet"
        );
        assert!(parse(b"not json", Path::new("p.json")).is_err());
        assert_eq!(
            parse(b"{\"version\":99,\"positions\":{}}", Path::new("p.json")).unwrap(),
            StoredFile::default(),
            "another version's file is left alone until the next save"
        );
        // What lands on disk comes back whole.
        let dir = std::env::temp_dir().join(format!(
            "arke-video-positions-{}-{}",
            std::process::id(),
            now()
        ));
        let path = dir.join("video_positions.json");
        save(&path, &file).unwrap();
        assert_eq!(load(&path).unwrap(), file, "a restart reads it back");
        std::fs::remove_dir_all(&dir).ok();
    }
}
