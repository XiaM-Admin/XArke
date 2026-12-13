//! Video playback runs in a separate process, `arke.exe --video-host`: decoders crash and hang on
//! damaged files, and the audio and CPU work stay out of Arke's process. The decoders themselves
//! are the pinned libVLC runtime the application prepared (`vlc_runtime.rs`), loaded only from that
//! private directory (`vlc.rs`).
//!
//! - One host plays one file; closing Quick Look ends it (the job object ends it with Arke even if
//!   it is stuck in a decoder).
//! - Control and metadata are one JSON message per line over stdin/stdout; the picture travels
//!   through shared memory ([`MappedFrames`]: a header and two frame slots) so the UI always reads
//!   the latest frame, never a queue.
//! - Arke's reader thread copies the newest slot, builds a `RenderImage` there (off the UI thread)
//!   and forwards it as a [`VideoEvent`]; the UI only swaps the `Arc`.
//! - A host that doesn't answer within [`OPEN_TIMEOUT`] ([`OPEN_TIMEOUT_NETWORK`] on a share), or
//!   that exits before the file is open (a crash), counts as unable to play the file.

use std::io::{BufRead, BufReader, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command as ProcessCommand, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_ALL_ACCESS, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile,
    OpenFileMappingW, PAGE_READWRITE, UnmapViewOfFile,
};

use crate::shell::{
    ShellError, VideoCommand, VideoEvent, VideoMeta, VideoOpenOptions, VideoPlayerHandle,
    VideoTrack, VideoTrackList,
};

/// Starts arke.exe as a video host only: no window, no tray, no settings.
pub(crate) const HOST_ARG: &str = "--video-host";
/// Version of the command/event messages. A host refuses a different one: an older or newer
/// `current_exe()` must not be driven by this build's protocol.
pub(crate) const PROTOCOL: u32 = 4;
/// Layout identity is checked before either process accesses slot metadata.
const FRAME_LAYOUT: u32 = 0x4156_0003;
/// Frames are fitted inside this, keeping their aspect ratio: UHD, the largest picture Quick Look
/// presents. A smaller stage asks for a smaller frame; the video is never upscaled.
pub(crate) const MAX_W: u32 = 3840;
pub(crate) const MAX_H: u32 = 2160;
/// The longest side a frame may have.
const MAX_SIDE: u32 = MAX_W;
/// The pixels a frame may have: a 3840 × 2160 landscape frame and a 2160 × 3840 portrait one
/// both fit.
const MAX_AREA: u64 = MAX_W as u64 * MAX_H as u64;
/// Two slots: the host writes the one the reader isn't on.
const SLOT_COUNT: usize = 2;
// Storage includes worst-case pitch (7 pixels) and line (31 rows) padding in either
// orientation. This does not enlarge the visible-area limit.
const SLOT_BYTES: usize = ((MAX_AREA as usize + 38 * MAX_SIDE as usize + 217) * 4 + 31) & !31;
/// The header has its own page so the frame slots start aligned.
const HEADER_BYTES: usize = 4096;
const AREA_BYTES: usize = HEADER_BYTES + SLOT_COUNT * SLOT_BYTES;
/// Longest opening a local file may take before it counts as unplayable.
#[cfg(not(test))]
const OPEN_TIMEOUT: Duration = Duration::from_secs(5);
#[cfg(test)]
const OPEN_TIMEOUT: Duration = Duration::from_millis(1500);
/// The same on a share, where the first read may have to wake a sleeping server.
#[cfg(not(test))]
const OPEN_TIMEOUT_NETWORK: Duration = Duration::from_secs(8);
#[cfg(test)]
const OPEN_TIMEOUT_NETWORK: Duration = Duration::from_millis(1500);
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;

/// The kind of track a selection command or a track error is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum TrackKind {
    Audio,
    Subtitle,
}

/// One audio or subtitle track, as the engine currently has it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Track {
    /// The engine's id for this track inside this media. Opaque: never an index into the list.
    pub(crate) id: i64,
    /// The engine's own label ("Track 1", "English", the ASS title).
    pub(crate) name: String,
    /// Whether the engine has this track selected right now.
    pub(crate) selected: bool,
}

/// What Arke asks of the running host.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) enum Command {
    /// The first and only Open of a host: the file, the frame limit and the buffer to fill.
    Open {
        path: PathBuf,
        max_w: u32,
        max_h: u32,
        autoplay: bool,
        volume: f32,
        muted: bool,
        /// Speed to play at (1 is normal), applied as soon as the file is loaded (a load resets a
        /// speed set before it).
        rate: f64,
        frames: String,
        /// Protocol version of this message (see [`PROTOCOL`]); a host refuses a mismatch.
        protocol: u32,
        /// The video runtime the application prepared, so the host can refuse a mixture.
        runtime_version: String,
        runtime_manifest: String,
    },
    Play,
    Pause,
    /// Show the next frame while paused.
    NextFrame,
    Seek {
        position_ms: u64,
    },
    SetVolume {
        volume: f32,
    },
    SetMuted {
        muted: bool,
    },
    SetRate {
        rate: f64,
    },
    /// Select an audio track by the engine id from [`Event::Tracks`].
    SelectAudio {
        id: i64,
    },
    /// Select a subtitle track by engine id, or `-1` for none.
    SelectSubtitle {
        id: i64,
    },
    /// Load an external subtitle file (local or UNC) into the running media.
    AttachSubtitle {
        path: PathBuf,
    },
    Close,
}

/// What the host reports back.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) enum Event {
    /// The file is open; the first frame follows.
    Ready {
        duration_ms: u64,
        width: u32,
        height: u32,
        has_audio: bool,
        /// One frame's duration in milliseconds; 0 when the file doesn't say.
        frame_ms: u32,
    },
    /// Playing, paused or ended, and where it is.
    State {
        playing: bool,
        ended: bool,
        position_ms: u64,
    },
    /// A frame is in the shared buffer, published as sequence `seq`.
    Frame { seq: u64, position_ms: u64 },
    /// The speed the engine plays at now (1 is normal), its own correction included.
    Rate { rate: f64 },
    /// The engine's audio and subtitle tracks, with the ones it has selected. Sent whenever the
    /// streams or the selection change; a setter returning success is not proof of either.
    Tracks {
        revision: u64,
        audio: Vec<Track>,
        subtitles: Vec<Track>,
    },
    /// A track request the engine refused; playback and the current selection carry on.
    TrackError { kind: TrackKind, reason: String },
    /// Playback stopped for good; `reason` says why.
    Error { reason: String },
}

/// The frame size for a `width` x `height` video fitted inside `max_w` x `max_h`: its own size when
/// it is smaller, even sides otherwise (what the video scaler wants). The result always fits a
/// slot ([`fits`]).
pub(crate) fn fit_size(width: u32, height: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    let (width, height) = (width.max(2), height.max(2));
    let (max_w, max_h) = (max_w.clamp(2, MAX_SIDE), max_h.clamp(2, MAX_SIDE));
    // A video that already fits keeps its own size, odd sides and all.
    if width <= max_w && height <= max_h && fits(width, height) {
        return (width, height);
    }
    let mut scale = (f64::from(max_w) / f64::from(width)).min(f64::from(max_h) / f64::from(height));
    // A box taller than the slot is wide (a portrait card) may still ask for too many pixels.
    if !fits(width, height) {
        let area = f64::from(width) * f64::from(height);
        scale = scale.min((MAX_AREA as f64 / area).sqrt());
    }
    let fit =
        |side: u32, max: u32| (((f64::from(side) * scale).round() as u32).max(2) & !1).min(max);
    let (mut w, mut h) = (fit(width, max_w), fit(height, max_h));
    // Rounding can leave a pixel or two over the area; even steps down close that.
    while !fits(w, h) {
        w = (w - 2).max(2);
        h = (h - 2).max(2);
    }
    (w, h)
}

/// Whether a frame of this size fits a slot: an area limit, so either orientation is fine.
const fn fits(width: u32, height: u32) -> bool {
    width >= 2
        && height >= 2
        && width <= MAX_SIDE
        && height <= MAX_SIDE
        && (width as u64) * (height as u64) <= MAX_AREA
}

/// Immutable visible geometry and addressable storage of one output generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FrameLayout {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) stride: u32,
    pub(crate) lines: u32,
    pub(crate) generation: u64,
}

impl FrameLayout {
    pub(crate) fn new(width: u32, height: u32, generation: u64) -> Result<Self, &'static str> {
        let layout = Self {
            width,
            height,
            stride: width
                .checked_mul(4)
                .and_then(|n| n.checked_add(31))
                .ok_or("pitch overflow")?
                & !31,
            lines: height.checked_add(31).ok_or("line overflow")? & !31,
            generation,
        };
        layout.byte_len()?;
        Ok(layout)
    }

    pub(crate) fn byte_len(self) -> Result<usize, &'static str> {
        let bytes = (self.stride as usize)
            .checked_mul(self.lines as usize)
            .ok_or("storage overflow")?;
        if !fits(self.width, self.height)
            || self.generation == 0
            || self.stride < self.width * 4
            || self.lines < self.height
            || !self.stride.is_multiple_of(32)
            || !self.lines.is_multiple_of(32)
            || bytes > SLOT_BYTES
        {
            return Err("invalid visible geometry or aligned frame storage");
        }
        Ok(bytes)
    }
}

/// The subtitle sidecars Quick Look offers by itself: files in the video's own folder whose name is
/// the video's stem plus `.ass`/`.ssa`, `.srt` or `.vtt` (either case), then files named
/// `<stem>.<tag>.srt` and the like (`movie.en.srt`, `movie.zh-CN.srt`, `movie.forced.ass`): the
/// release naming people actually have. Exact-stem files come first, ASS/SSA before SRT before
/// WebVTT, then tagged ones in tag order; the list is capped. No recursion, no other folders, no
/// download. An error (a share that is gone, a permission) is not a failure to play: the result is
/// simply empty.
///
/// The list travels in the `Open` message, so the choice is made once, before the first frame, and
/// the host never has to look at the media's folder itself.
pub(crate) fn sidecar_subtitles(video: &Path) -> Vec<PathBuf> {
    /// Most sidecars offered with one video: enough for a few languages, not a folder dump.
    const MAX_SIDECARS: usize = 8;
    let (Some(folder), Some(stem)) = (video.parent(), video.file_stem()) else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    let stem = stem.to_string_lossy();
    // (exact, extension, tag, file name) — the whole rank, so the order is the enumeration's
    // independent.
    let mut found: Vec<((u8, u8, String, String), PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let (Some(ext), Some(name_stem)) = (path.extension(), path.file_stem()) else {
            continue;
        };
        let ext_rank = match ext.to_string_lossy().to_ascii_lowercase().as_str() {
            // ASS/SSA share libass and the same precedence.
            "ass" | "ssa" => 0u8,
            "srt" => 1,
            "vtt" => 2,
            _ => continue,
        };
        let name_stem = name_stem.to_string_lossy();
        let (exact, tag) = if name_stem.eq_ignore_ascii_case(&stem) {
            (0u8, String::new())
        } else if let Some(tag) = tagged_stem(&name_stem, &stem) {
            (1u8, tag.to_ascii_lowercase())
        } else {
            continue;
        };
        let name = match path.file_name() {
            Some(name) => name.to_string_lossy().to_ascii_lowercase(),
            None => continue,
        };
        found.push(((exact, ext_rank, tag, name), path));
    }
    found.sort();
    found
        .into_iter()
        .take(MAX_SIDECARS)
        .map(|(_, path)| path)
        .collect()
}

/// The tag of a `<stem>.<tag>` subtitle name: what follows the video's stem and its dot
/// (`en`, `zh-CN`, `forced`). `None` when the name is not the stem plus a dot plus something.
fn tagged_stem<'a>(name: &'a str, stem: &str) -> Option<&'a str> {
    if !name.get(..stem.len())?.eq_ignore_ascii_case(stem) {
        return None;
    }
    let tag = name.get(stem.len()..)?.strip_prefix('.')?;
    (!tag.is_empty() && !tag.starts_with('.')).then_some(tag)
}
// ───────────────────────── Shared frames ─────────────────────────

const SLOT_FREE: u32 = 0;
const SLOT_WRITING: u32 = 1;
const SLOT_READING: u32 = 2;

/// Only the lease holder accesses pixels. Metadata stays unchanged for that lease.
#[repr(C)]
#[derive(Default)]
struct SlotHeader {
    lease: AtomicU32,
    width: AtomicU32,
    height: AtomicU32,
    stride: AtomicU32,
    lines: AtomicU32,
    generation: AtomicU64,
    sequence: AtomicU64,
    playback_position_ms: AtomicU64,
}

#[repr(C)]
struct Header {
    write_seq: AtomicU64,
    active_slot: AtomicU32,
    layout_identity: AtomicU32,
    /// At most one pipe wakeup is outstanding, acknowledged after the reader handles it.
    notification: AtomicU32,
    slots: [SlotHeader; SLOT_COUNT],
}

struct ReadLease<'a> {
    frames: &'a MappedFrames,
    slot: usize,
}

impl Drop for ReadLease<'_> {
    fn drop(&mut self) {
        self.frames.header().slots[self.slot]
            .lease
            .store(SLOT_FREE, Ordering::Release);
    }
}

/// One frame copied out of the shared buffer.
pub(crate) struct Frame {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) bgra: Vec<u8>,
}

/// A named section holding the frame slots, mapped in both processes.
pub(crate) struct MappedFrames {
    map: HANDLE,
    base: MEMORY_MAPPED_VIEW_ADDRESS,
    view: *mut u8,
}

// SAFETY: the view is plain memory in a section both processes map; Arke reads it on its reader
// thread and the host writes it on its own.
unsafe impl Send for MappedFrames {}

impl Drop for MappedFrames {
    fn drop(&mut self) {
        // SAFETY: both come from `create`/`attach` below and are released once, here.
        unsafe {
            let _ = UnmapViewOfFile(self.base);
            let _ = CloseHandle(self.map);
        }
    }
}

impl MappedFrames {
    /// Creates the buffer Arke reads and names it for the host.
    #[allow(
        clippy::cast_ptr_alignment,
        reason = "a mapped view starts at a page boundary, which satisfies Header's alignment"
    )]
    pub(crate) fn create() -> std::io::Result<(String, Self)> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let name = format!(
            r"Local\ArkeVideo-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let wide = windows::core::HSTRING::from(name.as_str());
        // SAFETY: plain Win32 calls; the section is mapped read-write for its whole size, which is
        // what every accessor below relies on, and both handles are released in `Drop`.
        unsafe {
            let map = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                None,
                PAGE_READWRITE,
                0,
                AREA_BYTES as u32,
                &wide,
            )?;
            let base = MapViewOfFile(map, FILE_MAP_ALL_ACCESS, 0, 0, AREA_BYTES);
            if base.Value.is_null() {
                let _ = CloseHandle(map);
                return Err(std::io::Error::last_os_error());
            }
            let frames = Self {
                map,
                base,
                view: base.Value.cast::<u8>(),
            };
            // SAFETY: this new section is exclusively initialized before its name is sent.
            frames.view.cast::<Header>().write(Header {
                write_seq: AtomicU64::new(0),
                active_slot: AtomicU32::new(0),
                layout_identity: AtomicU32::new(FRAME_LAYOUT),
                notification: AtomicU32::new(0),
                slots: std::array::from_fn(|_| SlotHeader::default()),
            });
            Ok((name, frames))
        }
    }

    /// Maps the buffer Arke created, by the name it sent in the Open command.
    pub(crate) fn attach(name: &str) -> std::io::Result<Self> {
        let wide = windows::core::HSTRING::from(name);
        // SAFETY: as in `create`; a name without a section fails at `OpenFileMappingW`.
        unsafe {
            let map = OpenFileMappingW(FILE_MAP_ALL_ACCESS.0, false, &wide)?;
            let base = MapViewOfFile(map, FILE_MAP_ALL_ACCESS, 0, 0, AREA_BYTES);
            if base.Value.is_null() {
                let _ = CloseHandle(map);
                return Err(std::io::Error::last_os_error());
            }
            let frames = Self {
                map,
                base,
                view: base.Value.cast::<u8>(),
            };
            if frames.header().layout_identity.load(Ordering::Acquire) != FRAME_LAYOUT {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "video frame layout mismatch",
                ));
            }
            Ok(frames)
        }
    }

    #[allow(
        clippy::cast_ptr_alignment,
        reason = "a mapped view starts at a page boundary, which satisfies Header's alignment"
    )]
    fn header(&self) -> &Header {
        // SAFETY: the view starts with the header and lives as long as `self`.
        unsafe { &*self.view.cast::<Header>() }
    }

    /// Try both slots without waiting for the UI. A slow reader keeps its lease across
    /// arbitrarily many producer frames; the producer can reuse the other slot.
    pub(crate) fn try_write(&self) -> Option<usize> {
        let first = 1 - self.header().active_slot.load(Ordering::Acquire) as usize % SLOT_COUNT;
        [first, 1 - first].into_iter().find(|&slot| {
            let meta = &self.header().slots[slot];
            if meta
                .lease
                .compare_exchange(
                    SLOT_FREE,
                    SLOT_WRITING,
                    Ordering::Acquire,
                    Ordering::Relaxed,
                )
                .is_err()
            {
                return false;
            }
            meta.sequence.store(0, Ordering::Relaxed);
            true
        })
    }

    /// # Safety
    /// The caller holds this slot's writer lease through the last pixel access.
    pub(crate) unsafe fn slot_data(&self, slot: usize) -> *mut u8 {
        assert!(slot < SLOT_COUNT);
        // SAFETY: the checked slot lies in this mapping.
        unsafe { self.view.add(HEADER_BYTES + slot * SLOT_BYTES) }
    }

    pub(crate) fn cancel_write(&self, slot: usize) {
        self.header().slots[slot]
            .lease
            .store(SLOT_FREE, Ordering::Release);
    }

    /// Publish only a completed, exclusively owned picture. Failure is never an old success.
    pub(crate) fn publish(
        &self,
        slot: usize,
        layout: FrameLayout,
        playback_position_ms: u64,
    ) -> Result<u64, &'static str> {
        layout.byte_len()?;
        let header = self.header();
        let meta = header.slots.get(slot).ok_or("invalid frame slot")?;
        if meta.lease.load(Ordering::Relaxed) != SLOT_WRITING {
            return Err("frame publication without a writer lease");
        }
        meta.width.store(layout.width, Ordering::Relaxed);
        meta.height.store(layout.height, Ordering::Relaxed);
        meta.stride.store(layout.stride, Ordering::Relaxed);
        meta.lines.store(layout.lines, Ordering::Relaxed);
        meta.generation.store(layout.generation, Ordering::Relaxed);
        meta.playback_position_ms
            .store(playback_position_ms, Ordering::Relaxed);
        let seq = header.write_seq.fetch_add(1, Ordering::AcqRel) + 1;
        meta.sequence.store(seq, Ordering::Relaxed);
        header.active_slot.store(slot as u32, Ordering::Release);
        meta.lease.store(SLOT_FREE, Ordering::Release);
        Ok(seq)
    }

    pub(crate) fn request_notification(&self) -> bool {
        self.header()
            .notification
            .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
    }

    fn acknowledge_notification(&self) {
        self.header().notification.store(0, Ordering::Release);
    }

    fn try_read(&self) -> Option<ReadLease<'_>> {
        let header = self.header();
        if header.write_seq.load(Ordering::Acquire) == 0 {
            return None;
        }
        let slot = header.active_slot.load(Ordering::Acquire) as usize;
        let meta = header.slots.get(slot)?;
        meta.lease
            .compare_exchange(
                SLOT_FREE,
                SLOT_READING,
                Ordering::Acquire,
                Ordering::Relaxed,
            )
            .ok()?;
        let lease = ReadLease { frames: self, slot };
        if meta.sequence.load(Ordering::Relaxed) == 0 {
            return None;
        }
        Some(lease)
    }

    #[cfg(test)]
    fn write_frame(
        &mut self,
        width: u32,
        height: u32,
        src_stride: usize,
        src: &[u8],
        position_ms: u64,
    ) -> Result<Option<u64>, &'static str> {
        let layout = FrameLayout::new(width, height, 1)?;
        let row = width as usize * 4;
        let required = src_stride
            .checked_mul(height as usize - 1)
            .and_then(|n| n.checked_add(row))
            .ok_or("source overflow")?;
        if src_stride < row || src.len() < required {
            return Err("short source frame");
        }
        let Some(slot) = self.try_write() else {
            return Ok(None);
        };
        // SAFETY: the writer lease and validated layout cover every destination row.
        unsafe {
            for y in 0..height as usize {
                std::ptr::copy_nonoverlapping(
                    src.as_ptr().add(y * src_stride),
                    self.slot_data(slot).add(y * layout.stride as usize),
                    row,
                );
            }
        }
        let result = self.publish(slot, layout, position_ms);
        if result.is_err() {
            self.cancel_write(slot);
        }
        result.map(Some)
    }

    /// The reader lease, not a sequence retry, excludes writes until the copy is complete.
    pub(crate) fn read_frame(&mut self) -> Option<Frame> {
        let lease = self.try_read()?;
        let meta = &self.header().slots[lease.slot];
        let layout = FrameLayout {
            width: meta.width.load(Ordering::Relaxed),
            height: meta.height.load(Ordering::Relaxed),
            stride: meta.stride.load(Ordering::Relaxed),
            lines: meta.lines.load(Ordering::Relaxed),
            generation: meta.generation.load(Ordering::Relaxed),
        };
        layout.byte_len().ok()?;
        let row = layout.width as usize * 4;
        let mut bgra = Vec::with_capacity(row * layout.height as usize);
        // SAFETY: the read lease excludes writers and the validated layout bounds all rows.
        let src = unsafe {
            std::slice::from_raw_parts(
                self.view.add(HEADER_BYTES + lease.slot * SLOT_BYTES),
                layout.stride as usize * layout.height as usize,
            )
        };
        for line in src.chunks_exact(layout.stride as usize) {
            bgra.extend_from_slice(&line[..row]);
        }
        Some(Frame {
            width: layout.width,
            height: layout.height,
            bgra,
        })
    }
}

// ───────────────────────── Arke side ─────────────────────────

/// Starts a host for `path` and hands back the player with the channel its events come on.
pub(crate) fn open(
    path: &Path,
    options: &VideoOpenOptions,
) -> Result<(Box<dyn VideoPlayerHandle>, flume::Receiver<VideoEvent>), ShellError> {
    // The exe may be mid-swap for an update: a host launched from it could run mixed bytes.
    // Playback starts again after the restart.
    if crate::update::is_replacing() {
        return Err(ShellError::Host(format!(
            "{} is updating; video plays again after the restart",
            crate::brand::NAME
        )));
    }
    // First use unpacks the bundled runtime; on every later start this is a verified directory
    // lookup. Called here, on the background thread that opens the player, so the wait never
    // reaches the UI thread.
    let runtime = prepared_runtime()?;
    open_with_runtime(path, options, Some(runtime))
}

/// Opens a player with the run-unpacked private runtime, waiting for it when this is the first use.
/// The caller is a background thread, so unpacking never blocks the UI.
fn prepared_runtime() -> Result<&'static crate::vlc_runtime::Prepared, ShellError> {
    crate::vlc_runtime::prepare().map_err(|e| ShellError::Host(e.to_string()))
}

/// Starts a host that loads the video runtime at `runtime` (a directory holding `libvlc.dll`).
/// `runtime` is `None` before the private runtime is ready: the host then reports that it can't
/// open the file, which is a runtime-preparation failure, not a codec one.
pub(crate) fn open_with_runtime(
    path: &Path,
    options: &VideoOpenOptions,
    runtime: Option<&crate::vlc_runtime::Prepared>,
) -> Result<(Box<dyn VideoPlayerHandle>, flume::Receiver<VideoEvent>), ShellError> {
    let (name, frames) = MappedFrames::create()
        .map_err(|e| ShellError::Host(format!("no shared memory for the video host: {e}")))?;
    let mut child =
        spawn(runtime).map_err(|e| ShellError::Host(format!("video host can't start: {e}")))?;
    let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        let _ = child.kill();
        return Err(ShellError::Host("no pipes to the video host".into()));
    };
    let request = Command::Open {
        path: path.to_path_buf(),
        max_w: options.max_w.clamp(2, MAX_SIDE),
        max_h: options.max_h.clamp(2, MAX_SIDE),
        autoplay: options.autoplay,
        volume: options.volume,
        muted: options.muted,
        rate: options.rate,
        frames: name,
        protocol: PROTOCOL,
        runtime_version: runtime.map_or_else(String::new, |r| r.version.clone()),
        runtime_manifest: runtime.map_or_else(String::new, |r| r.manifest.clone()),
    };
    let line = serde_json::to_string(&request)
        .map_err(|e| ShellError::Host(format!("can't encode the video request: {e}")))?;
    if writeln!(stdin, "{line}")
        .and_then(|()| stdin.flush())
        .is_err()
    {
        let _ = child.kill();
        return Err(ShellError::Host("the video host ended at once".into()));
    }
    let (tx, events) = flume::unbounded();
    let ready = Arc::new(AtomicBool::new(false));
    // The watchdog may only report on THIS session: a slow open whose Quick Look was already
    // closed (or replaced) must die with its session instead of erroring into the next one.
    let alive = Arc::new(AtomicBool::new(true));
    let reader = start_reader(
        stdout,
        frames,
        tx.clone(),
        Arc::clone(&ready),
        Arc::clone(&alive),
    );
    if reader.is_err() {
        let _ = child.kill();
        return Err(ShellError::Host("no thread to read the video".into()));
    }
    if start_watchdog(path, ready, tx, Arc::clone(&alive)).is_err() {
        let _ = child.kill();
        return Err(ShellError::Host("no thread to watch the video".into()));
    }
    let player = Session {
        child,
        stdin: Mutex::new(Some(stdin)),
        closed: AtomicBool::new(false),
        alive,
    };
    Ok((Box::new(player), events))
}

/// The host process and the pipe it reads commands from.
struct Session {
    child: Child,
    stdin: Mutex<Option<ChildStdin>>,
    closed: AtomicBool,
    /// Shared with the reader and watchdog threads; cleared when this session ends.
    alive: Arc<AtomicBool>,
}

impl Session {
    fn send(&self, command: &Command) {
        let Ok(line) = serde_json::to_string(command) else {
            return;
        };
        let mut guard = self.stdin.lock();
        if let Some(stdin) = guard.as_mut()
            && writeln!(stdin, "{line}")
                .and_then(|()| stdin.flush())
                .is_err()
        {
            *guard = None;
        }
    }
}

impl VideoPlayerHandle for Session {
    fn control(&self, command: VideoCommand) {
        self.send(&match command {
            VideoCommand::Play => Command::Play,
            VideoCommand::Pause => Command::Pause,
            VideoCommand::NextFrame => Command::NextFrame,
            VideoCommand::Seek(position_ms) => Command::Seek { position_ms },
            VideoCommand::SetVolume(volume) => Command::SetVolume { volume },
            VideoCommand::SetMuted(muted) => Command::SetMuted { muted },
            VideoCommand::SetRate(rate) => Command::SetRate { rate },
            VideoCommand::SelectAudio(id) => Command::SelectAudio { id },
            VideoCommand::SelectSubtitle(id) => Command::SelectSubtitle {
                id: id.unwrap_or(-1),
            },
            VideoCommand::AttachSubtitle(path) => Command::AttachSubtitle { path },
        });
    }

    fn close(&mut self) {
        if self.closed.swap(true, Ordering::Relaxed) {
            return;
        }
        self.alive.store(false, Ordering::Relaxed);
        self.send(&Command::Close);
        *self.stdin.lock() = None;
        // The host ends on Close; killing it anyway means a stuck decoder can't keep playing audio.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.close();
    }
}

/// One engine track as the UI sees it.
fn track_to_ui(track: Track) -> VideoTrack {
    VideoTrack {
        id: track.id,
        name: track.name,
        selected: track.selected,
    }
}

fn start_reader(
    stdout: ChildStdout,
    mut frames: MappedFrames,
    tx: flume::Sender<VideoEvent>,
    ready: Arc<AtomicBool>,
    alive: Arc<AtomicBool>,
) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name("video-host-read".into())
        .spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                let Ok(event) = serde_json::from_str::<Event>(&line) else {
                    continue;
                };
                let keep_going = match event {
                    Event::Ready {
                        duration_ms,
                        width,
                        height,
                        has_audio,
                        frame_ms,
                    } => {
                        ready.store(true, Ordering::Relaxed);
                        tx.send(VideoEvent::Ready(VideoMeta {
                            duration_ms,
                            width,
                            height,
                            has_audio,
                            frame_ms,
                        }))
                        .is_ok()
                    }
                    Event::State {
                        playing,
                        ended,
                        position_ms,
                    } => tx
                        .send(VideoEvent::State {
                            playing,
                            ended,
                            position_ms,
                        })
                        .is_ok(),
                    Event::Frame { position_ms, .. } => {
                        // One outstanding frame at most. Other events retain reliable ordering.
                        // A busy UI skips this wakeup and reads the newest slot on the next one.
                        let frame = if tx.is_empty() {
                            frames.read_frame()
                        } else {
                            None
                        };
                        frames.acknowledge_notification();
                        match frame.and_then(|frame| {
                            crate::media::bgra_to_render_image(
                                frame.width,
                                frame.height,
                                frame.bgra,
                            )
                        }) {
                            Some(image) => {
                                tx.send(VideoEvent::Frame { image, position_ms }).is_ok()
                            }
                            None => true,
                        }
                    }
                    Event::Rate { rate } => tx.send(VideoEvent::Rate(rate)).is_ok(),
                    Event::Tracks {
                        revision,
                        audio,
                        subtitles,
                    } => tx
                        .send(VideoEvent::Tracks(VideoTrackList {
                            revision,
                            audio: audio.into_iter().map(track_to_ui).collect(),
                            subtitles: subtitles.into_iter().map(track_to_ui).collect(),
                        }))
                        .is_ok(),
                    Event::TrackError { kind, reason } => tx
                        .send(VideoEvent::TrackError {
                            subtitle: kind == TrackKind::Subtitle,
                            reason,
                        })
                        .is_ok(),
                    Event::Error { reason } => tx.send(VideoEvent::Error(reason)).is_ok(),
                };
                if !keep_going {
                    break;
                }
            }
            // The host ended: a crash, or it was closed. A session that was already closed (its
            // Quick Look gone, or replaced by a newer one) stays silent.
            if alive.load(Ordering::Relaxed) {
                let _ = tx.send(VideoEvent::Error("the video host stopped".into()));
            }
        })
        .map(|_| ())
}

/// Gives up on a host that doesn't open the file in time: the UI shows the poster and says the
/// format can't be played here.
fn start_watchdog(
    path: &Path,
    ready: Arc<AtomicBool>,
    tx: flume::Sender<VideoEvent>,
    alive: Arc<AtomicBool>,
) -> std::io::Result<()> {
    let timeout = if arke_core::path::is_unc(path) {
        OPEN_TIMEOUT_NETWORK
    } else {
        OPEN_TIMEOUT
    };
    let path = path.to_path_buf();
    std::thread::Builder::new()
        .name("video-open-watch".into())
        .spawn(move || {
            let deadline = Instant::now() + timeout;
            while Instant::now() < deadline {
                if ready.load(Ordering::Relaxed) || !alive.load(Ordering::Relaxed) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            if alive.load(Ordering::Relaxed) && !ready.load(Ordering::Relaxed) {
                log::warn!(
                    "video host: {} did not open in {} ms",
                    path.display(),
                    timeout.as_millis()
                );
                let _ = tx.send(VideoEvent::Error("the video host did not answer".into()));
            }
        })
        .map(|_| ())
}

/// The command that starts a host: this exe with [`HOST_ARG`]; in tests the test binary running
/// only `tests::host_child`.
fn host_command() -> std::io::Result<ProcessCommand> {
    let exe = std::env::current_exe()?;
    let mut command = ProcessCommand::new(exe);
    if cfg!(test) {
        command
            .args([
                "video_host::tests::host_child",
                "--exact",
                "--ignored",
                "--nocapture",
                "--test-threads",
                "1",
            ])
            .env("ARKE_VIDEO_HOST_CHILD", "1");
    } else {
        command.arg(HOST_ARG);
    }
    Ok(command)
}

fn spawn(runtime: Option<&crate::vlc_runtime::Prepared>) -> std::io::Result<Child> {
    let mut command = host_command()?;
    if let Some(runtime) = runtime {
        // The only place the host learns where its runtime is: it never searches for a VLC.
        command.env("ARKE_VLC_RUNTIME", &runtime.dir);
    }
    // A diagnostic run can keep the host's own log: `ARKE_VIDEO_HOST_LOG=<file>` writes the
    // decoder's stderr there instead of discarding it (acceptance runs need the negotiated output
    // size and the engine's warnings). A normal run discards it.
    let stderr = std::env::var_os("ARKE_VIDEO_HOST_LOG").map_or_else(Stdio::null, |path| {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .map_or_else(|_| Stdio::null(), Stdio::from)
    });
    let child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(stderr)
        .creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS)
        .spawn()?;
    crate::thumb_host::end_with_arke(&child, "video");
    Ok(child)
}

// ───────────────────────── Host side ─────────────────────────

/// Entry point of `arke.exe --video-host`: waits for the Open command, plays until Close, and ends
/// with the pipe.
pub(crate) fn run() {
    // The host's own log (the decoder's warnings, the negotiated picture size) goes to stderr,
    // which the parent either discards or points at a file for a diagnostic run
    // (`ARKE_VIDEO_HOST_LOG`). `warn` by default: a normal run stays quiet.
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
        .format_timestamp_millis()
        .init();
    let (tx, rx) = flume::unbounded::<Command>();
    let _ = std::thread::Builder::new()
        .name("video-host-in".into())
        .spawn(move || {
            for line in std::io::stdin().lock().lines() {
                let Ok(line) = line else { break };
                if let Ok(command) = serde_json::from_str(&line)
                    && tx.send(command).is_err()
                {
                    break;
                }
            }
        });
    let mut out = std::io::stdout().lock();
    let Ok(Command::Open {
        path,
        max_w,
        max_h,
        autoplay,
        volume,
        muted,
        rate,
        frames,
        protocol,
        runtime_version,
        runtime_manifest,
    }) = rx.recv()
    else {
        return;
    };
    if protocol != PROTOCOL {
        send(
            &mut out,
            &Event::Error {
                reason: "the video host is a different version".into(),
            },
        );
        return;
    }
    let runtime_dir = std::env::var_os("ARKE_VLC_RUNTIME").map(PathBuf::from);
    if let Err(reason) =
        verify_runtime_identity(&runtime_version, &runtime_manifest, runtime_dir.as_deref())
    {
        send(&mut out, &Event::Error { reason });
        return;
    }
    let Ok(frames) = MappedFrames::attach(&frames) else {
        send(
            &mut out,
            &Event::Error {
                reason: "no shared memory to draw in".into(),
            },
        );
        return;
    };
    let mut player = match Player::open(
        &path,
        max_w,
        max_h,
        rate,
        volume,
        muted,
        frames,
        &runtime_version,
    ) {
        Ok(player) => player,
        Err(reason) => {
            send(&mut out, &Event::Error { reason });
            return;
        }
    };
    player.start(autoplay);
    loop {
        match rx.recv_timeout(player.idle()) {
            Ok(Command::Close) | Err(flume::RecvTimeoutError::Disconnected) => break,
            // A second Open never comes; ignore it rather than starting over. A timeout just
            // means no command arrived: report and pump the player below.
            Ok(Command::Open { .. }) | Err(flume::RecvTimeoutError::Timeout) => {}
            Ok(command) => player.command(command),
        }
        if let Some(event) = player.metadata() {
            send(&mut out, &event);
        }
        let mut failed = false;
        player.pump(&mut |event| {
            failed |= matches!(event, Event::Error { .. });
            send(&mut out, &event);
        });
        if failed {
            break;
        }
    }
}

/// The host checks, in the decoder process, that it was handed the runtime the application
/// prepared. An empty pair is the diagnostic/test path; `user-supplied` is the explicit user
/// replacement (its version is only logged); otherwise the configured directory's `libvlc.dll`
/// must hash to the identity carried in the Open message, and the loaded version is checked
/// against `runtime_version` by the engine before any media is opened.
fn verify_runtime_identity(
    version: &str,
    manifest: &str,
    runtime_dir: Option<&Path>,
) -> Result<(), String> {
    if version.is_empty() && manifest.is_empty() {
        return Ok(());
    }
    if manifest == "user-supplied" {
        return Ok(());
    }
    let hex = |text: &str| {
        text.len() == 64
            && text
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    };
    if version.is_empty() || !hex(manifest) {
        return Err("unrecognized video runtime identity".into());
    }
    let dir = runtime_dir.ok_or_else(|| "no video runtime directory was provided".to_string())?;
    let actual = crate::vlc_runtime::file_sha256(&dir.join("libvlc.dll"))?;
    if actual != manifest {
        return Err("the video runtime does not match the one this build prepared".into());
    }
    Ok(())
}

fn send(out: &mut impl Write, event: &Event) {
    let Ok(line) = serde_json::to_string(event) else {
        return;
    };
    let _ = writeln!(out, "{line}").and_then(|()| out.flush());
}

#[cfg(not(test))]
use crate::vlc::Player;
#[cfg(test)]
use fake::Player;

// Compile and test the real FFI/callback implementation as well as the protocol fake.
#[cfg(test)]
#[path = "vlc.rs"]
#[allow(
    dead_code,
    reason = "production engine included for direct callback regression tests"
)]
mod production_vlc;

/// Stands in for Media Foundation in the tests, which have no codecs to lean on: the file name
/// chooses what happens and frames are plain colors at 30 fps for a minute.
#[cfg(test)]
mod fake {
    use super::{Command, Duration, Event, Instant, MappedFrames, Path};

    const FRAME: Duration = Duration::from_millis(33);
    const STATE: Duration = Duration::from_millis(250);

    #[allow(
        clippy::struct_excessive_bools,
        reason = "the stand-in player's state needs its four flags"
    )]
    pub(crate) struct Player {
        frames: MappedFrames,
        width: u32,
        height: u32,
        duration_ms: u64,
        position_ms: u64,
        playing: bool,
        ended: bool,
        ready: bool,
        /// A command changed the state; a State event is due.
        dirty: bool,
        seq: u64,
        last_frame: Instant,
        last_state: Option<Instant>,
    }

    impl Player {
        pub(crate) fn open(
            path: &Path,
            max_w: u32,
            max_h: u32,
            _rate: f64,
            _volume: f32,
            _muted: bool,
            frames: MappedFrames,
            _expected_version: &str,
        ) -> Result<Self, String> {
            let name = path
                .file_name()
                .map_or_default(|n| n.to_string_lossy().into_owned());
            if name.starts_with("hang") {
                loop {
                    std::thread::sleep(Duration::from_secs(60));
                }
            }
            if name.starts_with("crash") {
                std::process::exit(3);
            }
            if name.starts_with("error") {
                return Err("cannot play this file (test)".into());
            }
            if name.starts_with("slow") {
                std::thread::sleep(Duration::from_millis(300));
            }
            let (width, height) = (max_w.clamp(2, 64), max_h.clamp(2, 36));
            Ok(Self {
                frames,
                width,
                height,
                duration_ms: 60_000,
                position_ms: 0,
                playing: false,
                ended: false,
                ready: false,
                dirty: true,
                seq: 0,
                last_frame: Instant::now(),
                last_state: None,
            })
        }

        /// The stand-in has nothing to prepare: the file is already "open".
        pub(crate) fn start(&mut self, autoplay: bool) {
            if autoplay {
                self.command(Command::Play);
            }
        }

        /// No engine to ask: the size and length are the ones `open` decided on.
        #[allow(
            clippy::unused_self,
            reason = "the engine's version reads the player; the stand-in has nothing to ask"
        )]
        pub(crate) fn metadata(&mut self) -> Option<Event> {
            None
        }

        pub(crate) fn command(&mut self, command: Command) {
            match command {
                Command::Open { .. }
                | Command::Close
                | Command::SetVolume { .. }
                | Command::SetMuted { .. }
                | Command::SetRate { .. }
                | Command::SelectAudio { .. }
                | Command::SelectSubtitle { .. }
                | Command::AttachSubtitle { .. } => {}
                Command::Play => {
                    if self.ended {
                        self.position_ms = 0;
                        self.ended = false;
                    }
                    self.playing = true;
                    self.dirty = true;
                }
                Command::Pause => {
                    self.playing = false;
                    self.dirty = true;
                }
                Command::NextFrame => {
                    self.position_ms =
                        (self.position_ms + FRAME.as_millis() as u64).min(self.duration_ms);
                    self.write_frame();
                    self.dirty = true;
                }
                Command::Seek { position_ms } => {
                    self.position_ms = position_ms.min(self.duration_ms);
                    self.ended = false;
                    self.write_frame();
                    self.dirty = true;
                }
            }
        }

        pub(crate) fn pump(&mut self, emit: &mut dyn FnMut(Event)) {
            if !self.ready {
                self.ready = true;
                emit(Event::Ready {
                    duration_ms: self.duration_ms,
                    width: self.width,
                    height: self.height,
                    has_audio: true,
                    frame_ms: FRAME.as_millis() as u32,
                });
            }
            if self.playing && !self.ended && self.last_frame.elapsed() >= FRAME {
                self.last_frame = Instant::now();
                self.position_ms = (self.position_ms + 33).min(self.duration_ms);
                self.write_frame();
                if self.frames.request_notification() {
                    emit(Event::Frame {
                        seq: self.seq,
                        position_ms: self.position_ms,
                    });
                }
                if self.position_ms >= self.duration_ms {
                    self.playing = false;
                    self.ended = true;
                    self.dirty = true;
                }
            }
            let due = self
                .last_state
                .is_none_or(|at: Instant| at.elapsed() >= STATE);
            if self.dirty && due {
                self.last_state = Some(Instant::now());
                self.dirty = false;
                emit(Event::State {
                    playing: self.playing,
                    ended: self.ended,
                    position_ms: self.position_ms,
                });
            }
        }

        pub(crate) fn idle(&self) -> Duration {
            if self.playing {
                Duration::from_millis(5)
            } else {
                Duration::from_millis(25)
            }
        }

        fn write_frame(&mut self) {
            let bytes = (self.position_ms % 251) as u8;
            let pixels = vec![bytes; (self.width as usize) * (self.height as usize) * 4];
            if let Some(seq) = self
                .frames
                .write_frame(
                    self.width,
                    self.height,
                    self.width as usize * 4,
                    &pixels,
                    self.position_ms,
                )
                .expect("valid fake frame")
            {
                self.seq = seq;
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The host process in tests: the test binary started by [`host_command`] runs only this.
    #[test]
    #[ignore = "started by the video host tests as their host process"]
    #[allow(
        clippy::print_stdout,
        reason = "ends the harness's line so replies start on their own"
    )]
    fn host_child() {
        if std::env::var_os("ARKE_VIDEO_HOST_CHILD").is_some() {
            // The harness has printed "test ... " without a line break: events start on a line of
            // their own.
            println!();
            run();
            std::process::exit(0);
        }
    }

    fn options() -> VideoOpenOptions {
        VideoOpenOptions {
            max_w: 320,
            max_h: 180,
            autoplay: true,
            volume: 1.0,
            muted: false,
            rate: 1.0,
        }
    }

    fn wait(rx: &flume::Receiver<VideoEvent>, what: &str) -> VideoEvent {
        rx.recv_timeout(Duration::from_secs(20))
            .unwrap_or_else(|e| panic!("no {what}: {e}"))
    }

    /// The host only accepts the runtime the application prepared: a wrong digest, a missing
    /// directory or an unknown identity is refused before any media is opened.
    #[test]
    fn runtime_identities_are_verified_in_the_host() {
        let temp = std::env::temp_dir().join(format!("arke-identity-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp);
        std::fs::create_dir_all(&temp).expect("a directory");
        let dll = temp.join("libvlc.dll");
        std::fs::write(&dll, b"libvlc").expect("a file");
        assert!(
            verify_runtime_identity("", "", Some(&temp)).is_ok(),
            "test path"
        );
        assert!(
            verify_runtime_identity("", "user-supplied", None).is_ok(),
            "explicit user runtime"
        );
        let digest = crate::vlc_runtime::file_sha256(&dll).expect("hashed");
        assert!(verify_runtime_identity("3.0.24", &digest, Some(&temp)).is_ok());
        let wrong = "0".repeat(64);
        assert!(
            verify_runtime_identity("3.0.24", &wrong, Some(&temp)).is_err(),
            "wrong digest"
        );
        assert!(
            verify_runtime_identity("3.0.24", &digest, None).is_err(),
            "no directory"
        );
        assert!(verify_runtime_identity("3.0.24", "not-a-digest", Some(&temp)).is_err());
        assert!(
            verify_runtime_identity("", &digest, Some(&temp)).is_err(),
            "no version"
        );
        std::fs::write(&dll, b"other").expect("edited");
        assert!(
            verify_runtime_identity("3.0.24", &digest, Some(&temp)).is_err(),
            "changed bytes"
        );
        let _ = std::fs::remove_dir_all(&temp);
    }

    /// During an update replacement no host may launch from the exe being swapped.
    #[test]
    fn opening_a_video_while_an_update_replaces_the_exe_is_refused() {
        crate::update::begin_replacing();
        let result = open(Path::new(r"C:\clips\holiday.mp4"), &options());
        crate::update::end_replacing();
        assert!(
            matches!(result, Err(ShellError::Host(ref reason)) if reason.contains("updating")),
            "refused: {:?}",
            result.err()
        );
        assert!(!crate::update::is_replacing(), "the gate is cleared after");
    }

    #[test]
    fn a_written_frame_reads_back_whole() {
        let (_, mut frames) = MappedFrames::create().expect("a buffer");
        assert!(frames.read_frame().is_none(), "no frame before the first");
        let pixels: Vec<u8> = (0..4 * 4 * 4).map(|i| i as u8).collect();
        let seq = frames.write_frame(4, 4, 16, &pixels, 40);
        assert_eq!(seq, Ok(Some(1)));
        let frame = frames.read_frame().expect("the frame");
        assert_eq!((frame.width, frame.height), (4, 4));
        assert_eq!(frame.bgra, pixels);
    }

    /// The host writes while Arke reads: a frame is either wholly one or wholly the other, never a
    /// mix, and a torn copy is retried or skipped.
    #[test]
    fn a_frame_read_while_it_is_replaced_is_never_half_written() {
        let (name, mut writer) = MappedFrames::create().expect("a buffer");
        let mut reader = MappedFrames::attach(&name).expect("a second view");
        let (w, h) = (32u32, 18u32);
        let done = Arc::new(AtomicBool::new(false));
        let writing = Arc::clone(&done);
        let thread = std::thread::spawn(move || {
            let mut ink = 0u8;
            while !writing.load(Ordering::Relaxed) {
                let pixels = vec![ink; (w * h * 4) as usize];
                writer
                    .write_frame(w, h, (w * 4) as usize, &pixels, 0)
                    .expect("valid frame");
                ink = ink.wrapping_add(51);
            }
        });
        let mut seen = 0;
        // Read until the writer has published a good number of frames, within a deadline: a fixed
        // count of reads can run out before the writer thread gets the CPU under a loaded test run,
        // and "no torn frame" is only meaningful once some frames were read.
        let deadline = Instant::now() + Duration::from_secs(10);
        while seen < 2_000 && Instant::now() < deadline {
            if let Some(frame) = reader.read_frame() {
                seen += 1;
                let first = &frame.bgra[..4];
                let (pixels, _) = frame.bgra.as_chunks::<4>();
                assert!(
                    pixels.iter().all(|p| p.as_slice() == first),
                    "a torn frame was handed out"
                );
            }
        }
        done.store(true, Ordering::Relaxed);
        thread.join().expect("the writer");
        assert!(seen > 0, "nothing was read");
    }

    #[test]
    fn commands_and_events_survive_the_pipe() {
        let line = serde_json::to_string(&Command::Seek { position_ms: 1500 }).expect("encoded");
        assert!(matches!(
            serde_json::from_str::<Command>(&line),
            Ok(Command::Seek { position_ms: 1500 })
        ));
        let line = serde_json::to_string(&Event::Frame {
            seq: 7,
            position_ms: 210,
        })
        .expect("encoded");
        assert!(matches!(
            serde_json::from_str::<Event>(&line),
            Ok(Event::Frame {
                seq: 7,
                position_ms: 210
            })
        ));
    }

    /// Track snapshots and track requests survive the pipe, and "off" has its own wire form.
    #[test]
    fn track_messages_round_trip() {
        let event = Event::Tracks {
            revision: 3,
            audio: vec![Track {
                id: 2,
                name: "English stereo".into(),
                selected: true,
            }],
            subtitles: vec![
                Track {
                    id: 5,
                    name: "\u{5185}\u{5d4c} ASS".into(),
                    selected: false,
                },
                Track {
                    id: 6,
                    name: "Track 2".into(),
                    selected: true,
                },
            ],
        };
        let line = serde_json::to_string(&event).expect("encoded");
        let back: Event = serde_json::from_str(&line).expect("decoded");
        match back {
            Event::Tracks {
                revision,
                audio,
                subtitles,
            } => {
                assert_eq!(revision, 3);
                assert_eq!(audio[0].id, 2);
                assert!(audio[0].selected);
                assert_eq!(subtitles[0].name, "内嵌 ASS");
                assert!(subtitles[1].selected);
            }
            _ => panic!("not a track snapshot"),
        }
        let off = serde_json::to_string(&Command::SelectSubtitle { id: -1 }).expect("encoded");
        assert!(matches!(
            serde_json::from_str::<Command>(&off),
            Ok(Command::SelectSubtitle { id: -1 })
        ));
        let attach = serde_json::to_string(&Command::AttachSubtitle {
            path: PathBuf::from(r"\\nas\share\影片.srt"),
        })
        .expect("encoded");
        assert!(matches!(
            serde_json::from_str::<Command>(&attach),
            Ok(Command::AttachSubtitle { path }) if path == Path::new(r"\\nas\share\影片.srt")
        ));
        let error = serde_json::to_string(&Event::TrackError {
            kind: TrackKind::Subtitle,
            reason: "not a subtitle file".into(),
        })
        .expect("encoded");
        assert!(matches!(
            serde_json::from_str::<Event>(&error),
            Ok(Event::TrackError {
                kind: TrackKind::Subtitle,
                ..
            })
        ));
    }

    /// The sidecars Quick Look offers by itself: the exact stem first (`ASS`/`SSA` before `.srt`),
    /// then language-tagged files, and nothing from another folder or with a different stem.
    #[test]
    fn sidecars_are_the_videos_own_stem() {
        let root = std::env::temp_dir().join(format!("arke-sidecars-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("a temporary folder");
        let video = root.join("Holiday 2026.mp4");
        for name in [
            "Holiday 2026.srt",
            "Holiday 2026.ASS",
            "Holiday 2026.zh.srt",
            "Other.srt",
        ] {
            std::fs::write(root.join(name), b"1\n").expect("a fixture");
        }
        std::fs::create_dir_all(root.join("sub")).expect("a folder");
        std::fs::write(root.join("sub").join("Holiday 2026.srt"), b"1\n").expect("a fixture");

        let found = sidecar_subtitles(&video);
        let names: Vec<String> = found
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            [
                "Holiday 2026.ASS",
                "Holiday 2026.srt",
                "Holiday 2026.zh.srt"
            ],
            "the exact stem first (either case), then the tagged one, nothing from a subfolder"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Release-style sidecars: `<stem>.<tag>.ass/ssa/srt/vtt`, ranked deterministically, with
    /// empty tags and other stems left out.
    #[test]
    fn language_tagged_sidecars_follow_the_exact_stem() {
        let root = std::env::temp_dir().join(format!("arke-sidecars-tags-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("a temporary folder");
        let video = root.join("Movie.mp4");
        for name in [
            "Movie.srt",
            "Movie.ASS",
            "Movie.en.srt",
            "Movie.zh-CN.srt",
            "Movie.forced.ass",
            "Movie.jp.ssa",
            "Movie.de.vtt",
            "Movie..srt",
            "Moviex.en.srt",
            "Other.en.srt",
        ] {
            std::fs::write(root.join(name), b"1\n").expect("a fixture");
        }

        let names: Vec<String> = sidecar_subtitles(&video)
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            [
                "Movie.ASS",
                "Movie.srt",
                "Movie.forced.ass",
                "Movie.jp.ssa",
                "Movie.en.srt",
                "Movie.zh-CN.srt",
                "Movie.de.vtt"
            ],
            "exact stem first, ASS/SSA then SRT then VTT, tags alphabetical, junk left out"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A folder full of sidecars offers a bounded list, in rank order.
    #[test]
    fn sidecar_lists_are_capped() {
        let root = std::env::temp_dir().join(format!("arke-sidecars-cap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("a temporary folder");
        let video = root.join("Movie.mp4");
        for tag in 1..=12 {
            let name = format!("Movie.a{tag:02}.srt");
            std::fs::write(root.join(name), b"1\n").expect("a fixture");
        }

        let names: Vec<String> = sidecar_subtitles(&video)
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names.len(), 8, "bounded: {names:?}");
        assert_eq!(names.first().map(String::as_str), Some("Movie.a01.srt"));
        assert_eq!(names.last().map(String::as_str), Some("Movie.a08.srt"));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A speed asked for reaches the host as its own command, and the speed it settled on comes
    /// back as an event: the UI shows only what the engine reports.
    #[test]
    fn set_rate_round_trips() {
        let line = serde_json::to_string(&Command::SetRate { rate: 1.5 }).expect("encoded");
        assert!(matches!(
            serde_json::from_str::<Command>(&line),
            Ok(Command::SetRate { rate }) if (rate - 1.5).abs() < f64::EPSILON
        ));
        let line = serde_json::to_string(&Event::Rate { rate: 0.75 }).expect("encoded");
        assert!(matches!(
            serde_json::from_str::<Event>(&line),
            Ok(Event::Rate { rate }) if (rate - 0.75).abs() < f64::EPSILON
        ));
        // The open carries the speed too, so a new video starts at the one last chosen.
        let line = serde_json::to_string(&Command::Open {
            path: PathBuf::from(r"C:\clips\holiday.mp4"),
            max_w: 1920,
            max_h: 1080,
            autoplay: false,
            volume: 1.,
            muted: false,
            rate: 2.,
            frames: "arke-video".into(),
            protocol: PROTOCOL,
            runtime_version: "3.0.24 Vetinari".into(),
            runtime_manifest: "0123456789abcdef0123456789abcdef".into(),
        })
        .expect("encoded");
        assert!(matches!(
            serde_json::from_str::<Command>(&line),
            Ok(Command::Open { rate, .. }) if (rate - 2.).abs() < f64::EPSILON
        ));
    }

    /// A portrait video in a box the stage's long side on both axes (the orientation isn't known
    /// when the player starts): it keeps its height, and the slot's area, not its 1080 height,
    /// is what bounds it.
    #[test]
    fn a_portrait_frame_keeps_its_height() {
        assert_eq!(fit_size(1080, 1920, 1920, 1920), (1080, 1920));
        assert_eq!(fit_size(2160, 3840, 1920, 1920), (1080, 1920));
        assert_eq!(fit_size(3840, 2160, 1920, 1920), (1920, 1080));
        // A 1280 × 800 window: the stage's long side is about 1126 device pixels.
        let (w, h) = fit_size(1080, 1920, 1126, 1126);
        assert_eq!((w, h), (632, 1126));
        assert!(fits(w, h));
        assert_eq!(w % 2, 0, "the scaler wants even sides");
        assert!(
            (i64::from(w) * 16 - i64::from(h) * 9).abs() <= 32,
            "9:16 kept: {w} × {h}"
        );
    }

    /// Whatever comes in, the size handed back fits a slot: never more than 3840 × 2160 pixels
    /// and never a side over 3840, so a write can't run past the slot whatever the stage asks.
    #[test]
    fn fit_size_never_exceeds_the_slot() {
        let sides = [
            1, 2, 3, 7, 16, 100, 1079, 1080, 1081, 1920, 1921, 2000, 2160, 2161, 3840, 4000, 7680,
        ];
        let boxes = [1, 2, 100, 640, 1126, 1920, 2160, 2560, 3840, 4400, 7680];
        for &w in &sides {
            for &h in &sides {
                for &mw in &boxes {
                    for &mh in &boxes {
                        let (fw, fh) = fit_size(w, h, mw, mh);
                        assert!(
                            fits(fw, fh),
                            "fit_size({w}, {h}, {mw}, {mh}) = {fw} × {fh} doesn't fit a slot"
                        );
                        // Smaller than what was asked for, or the same: never scaled up.
                        assert!(
                            fw <= w.max(2) && fh <= h.max(2),
                            "upscaled {w} × {h} to {fw} × {fh}"
                        );
                    }
                }
            }
        }
    }

    /// A slot holds a portrait frame at full size, and one with too many pixels is refused without
    /// disturbing the frame already there.
    #[test]
    fn a_portrait_frame_fits_a_slot() {
        let (_, mut frames) = MappedFrames::create().expect("a buffer");
        let (w, h) = (2160u32, 3840u32);
        let seq = frames.write_frame(w, h, (w * 4) as usize, &vec![0; (w * h * 4) as usize], 0);
        assert_eq!(seq, Ok(Some(1)), "the portrait frame was written");
        let frame = frames.read_frame().expect("the frame");
        assert_eq!((frame.width, frame.height), (2160, 3840));

        // Over the slot now: more than 3840 pixels a side, or more than 3840 × 2160 of them.
        for (w, h) in [(3842u32, 1080u32), (2162, 3840), (3842, 2170), (4096, 2160)] {
            let seq =
                frames.write_frame(w, h, (w * 4) as usize, &vec![0; (w * h * 4) as usize], 10);
            assert!(seq.is_err(), "{w} x {h} was refused");
        }
        let frame = frames.read_frame().expect("the frame is still there");
        assert_eq!((frame.width, frame.height), (2160, 3840));
    }

    #[test]
    fn aligned_storage_covers_uhd_portrait_and_odd_visible_edges() {
        for (w, h) in [
            (3840, 2160),
            (2160, 3840),
            (3839, 2159),
            (2159, 3839),
            (7, 3),
        ] {
            let layout = FrameLayout::new(w, h, 1).unwrap();
            assert_eq!(layout.stride % 32, 0);
            assert_eq!(layout.lines % 32, 0);
            assert!(layout.byte_len().unwrap() <= SLOT_BYTES);
            let (_, mut frames) = MappedFrames::create().unwrap();
            let pixels = vec![0x5a; w as usize * h as usize * 4];
            assert_eq!(
                frames.write_frame(w, h, w as usize * 4, &pixels, 0),
                Ok(Some(1))
            );
            let frame = frames.read_frame().unwrap();
            assert_eq!((frame.width, frame.height), (w, h));
            assert_eq!(frame.bgra, pixels);
        }
        assert!(FrameLayout::new(3840, 2176, 1).is_err());
        let mut bad = FrameLayout::new(2, 2, 1).unwrap();
        bad.stride = u32::MAX - 31;
        assert!(bad.byte_len().is_err());
    }

    #[test]
    fn a_slow_reader_keeps_exclusive_pixels_across_many_publications() {
        let (name, mut writer) = MappedFrames::create().unwrap();
        let reader = MappedFrames::attach(&name).unwrap();
        writer.write_frame(7, 3, 28, &[0x11; 84], 0).unwrap();
        let lease = reader.try_read().unwrap();
        let held = lease.slot;
        for ink in 2..20u8 {
            assert!(
                writer
                    .write_frame(7, 3, 28, &[ink; 84], 0)
                    .unwrap()
                    .is_some()
            );
            assert_ne!(
                writer.header().active_slot.load(Ordering::Acquire) as usize,
                held
            );
        }
        // SAFETY: the read lease still excludes the writer after eighteen publications.
        let first_row = unsafe {
            std::slice::from_raw_parts(reader.view.add(HEADER_BYTES + held * SLOT_BYTES), 28)
        };
        assert_eq!(first_row, &[0x11; 28]);
        drop(lease);
        let a = writer.try_write().unwrap();
        let b = writer.try_write().unwrap();
        assert_ne!(a, b);
        assert!(writer.try_write().is_none());
        writer.cancel_write(a);
        writer.cancel_write(b);
    }

    #[test]
    fn publication_errors_and_layout_mismatches_are_explicit() {
        let (name, frames) = MappedFrames::create().unwrap();
        let layout = FrameLayout::new(4, 4, 1).unwrap();
        assert!(frames.publish(0, layout, 0).is_err());
        let slot = frames.try_write().unwrap();
        let mut invalid = layout;
        invalid.lines = 2;
        assert!(frames.publish(slot, invalid, 0).is_err());
        assert_eq!(frames.header().write_seq.load(Ordering::Relaxed), 0);
        frames.cancel_write(slot);
        frames
            .header()
            .layout_identity
            .store(FRAME_LAYOUT - 1, Ordering::Release);
        assert!(MappedFrames::attach(&name).is_err());
    }

    #[test]
    fn frame_wakeups_are_bounded_until_reader_acknowledges() {
        let (_, frames) = MappedFrames::create().unwrap();
        assert!(frames.request_notification());
        for _ in 0..1000 {
            assert!(!frames.request_notification());
        }
        frames.acknowledge_notification();
        assert!(frames.request_notification());
    }

    /// A real host process opens a file, reports its metadata, sends frames, seeks and pauses.
    #[test]
    fn a_host_plays_a_file() {
        let path = PathBuf::from(r"C:\clips\holiday.mp4");
        let (mut player, events) = open(&path, &options()).expect("a host");
        match wait(&events, "metadata") {
            VideoEvent::Ready(meta) => {
                assert_eq!(meta.duration_ms, 60_000);
                assert!(meta.width > 0 && meta.height > 0);
                assert!(meta.has_audio);
                assert!(
                    (1..100).contains(&meta.frame_ms),
                    "one frame's duration came through: {meta:?}"
                );
            }
            _ => panic!("no metadata"),
        }
        loop {
            match wait(&events, "a frame") {
                VideoEvent::Frame { image, .. } => {
                    assert!(image.size(0).width.0 > 0);
                    break;
                }
                VideoEvent::State { .. } => {}
                _ => panic!("unexpected event"),
            }
        }
        player.control(VideoCommand::Seek(30_000));
        loop {
            if let VideoEvent::State { position_ms, .. } = wait(&events, "the seek")
                && position_ms >= 30_000
            {
                break;
            }
        }
        player.control(VideoCommand::Pause);
        player.close();
    }

    /// A host that exits before the file is open (a crash) is reported, not hung on. The player
    /// stays alive as in the app: dropping it closes the session, which deliberately stays silent.
    #[test]
    fn a_crashing_host_is_reported() {
        let path = PathBuf::from(r"C:\clips\crash.mp4");
        let (_player, events) = open(&path, &options()).expect("a host");
        assert!(matches!(wait(&events, "an error"), VideoEvent::Error(_)));
    }

    /// A file its decoder refuses is reported at once.
    #[test]
    fn a_file_that_cannot_be_played_is_reported() {
        let path = PathBuf::from(r"C:\clips\error.mp4");
        let (_player, events) = open(&path, &options()).expect("a host");
        assert!(matches!(wait(&events, "an error"), VideoEvent::Error(_)));
    }

    /// Closing (or replacing) a session before its open finishes must not error into whatever
    /// session comes next: the old watchdog dies with its own session.
    #[test]
    fn a_closed_session_never_errors_into_the_next_one() {
        let (player, events) = open(Path::new(r"C:\clips\hang.mp4"), &options()).expect("a host");
        drop(player);
        // The old session's watchdog would fire after OPEN_TIMEOUT; the closed session keeps its
        // mouth shut, so nothing arrives even once that deadline passes.
        std::thread::sleep(OPEN_TIMEOUT + Duration::from_millis(300));
        let quiet = matches!(
            events.try_recv(),
            Err(flume::TryRecvError::Empty | flume::TryRecvError::Disconnected)
        );
        assert!(quiet, "a closed session still sent an event");
    }

    /// A host stuck before the file opens is given up on after the timeout.
    #[test]
    fn a_host_that_never_opens_is_given_up_on() {
        let path = PathBuf::from(r"C:\clips\hang.mp4");
        let started = Instant::now();
        // The player stays alive: dropping it would close (and kill) the host it started.
        let (_player, events) = open(&path, &options()).expect("a host");
        assert!(matches!(wait(&events, "an error"), VideoEvent::Error(_)));
        assert!(started.elapsed() >= OPEN_TIMEOUT, "waited for the timeout");
        assert!(
            started.elapsed() < OPEN_TIMEOUT * 4,
            "gave up soon after the timeout"
        );
    }
}
