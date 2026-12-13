# Out-of-Process Media Hosts & Player Contracts

> Executable contracts for features that play or decode media in a separate process
> (`thumb_host.rs`, `video_host.rs` + `vlc.rs`) and hand results to the UI through the `Shell`
> trait. Learned from the Quick Look video preview task
> (`.trellis/tasks/11-30-quick-look-video-preview/`) and rewritten for the libVLC engine
> (`.trellis/tasks/12-07-video-vlc-*`).
>
> **Video plays through libVLC 3.0.24, not Media Foundation.** The engine is a private runtime the
> application unpacks from its own executable (`vlc_runtime.rs`). Its picture goes into the shared
> frame ring from libVLC's *own* output thread through the stable `vmem` callbacks (`vlc.rs`), so
> subtitles are composited by the engine and there is exactly one CPU copy on the way to the UI.

## Repaired contracts — 2026-12-08 (supersede contradictory text below)

The independent audit's failures are repaired in code; the sections further down still contain the
old (wrong) descriptions and must be read through these invariants:

- **Geometry:** `vmem_setup` declares the selected track's visible size; pitch/lines are padded
  separately and validated with checked byte capacity. `Ready` carries the source's visible size;
  the shared slot carries the stage-fitted size. Callback display counts, successful publications
  and the sampled playback position are separate counters (the position is not a frame PTS).
- **Frame ring:** per-slot CAS leases (`SLOT_FREE/WRITING/READING`) with per-picture layout and
  generation; a reader releases only after its copy; a slow reader blocks only the other slot;
  wakeups are one-outstanding CAS notifications acknowledged by the reader. `vmem_lock` always
  returns valid aligned backing (owned discard buffer while stopping or when both slots are held).
- **Lifecycle:** `Player` owns instance/media/player once and releases each once (partial
  construction included); only attached events are detached; callback state and buffers live
  through synchronous `player_stop` AND `player_release`. A picture track reaching 5 s of playback
  position with zero output callbacks is a session error ("produced no picture"), not a silent
  poster.
- **Runtime identity:** the app sends the prepared runtime's `libvlc.dll` SHA-256 (or
  `user-supplied`) plus the pinned version in `Open`; the host hashes the configured directory's
  DLL before opening media and the engine compares the loaded version prefix. A user-supplied
  runtime is hashed but never loaded in Arke's process. `prepare()` caches success only: a failed
  attempt retries on the next open (mutex-serialized, success published once).
- **Runtime cache:** the payload is validated (paths, budgets, inventory, entry types) before any
  write; publication is a handle rename that cannot replace an existing identity; a damaged or
  unexpected cache is retained with a controlled error; only the exact legacy top-level
  `inuse-<pid>.lock` with a dead pid is migrated; markers otherwise live outside the tree.
- **Subtitles:** adjacent sidecars are offered only after playback started and the embedded
  streams have settled; the confirmation baseline is taken at attach time. A user
  Select/Attach/Off cancels an unconfirmed attach, so late growth can never override it.
- **Same-media re-open (stage grew):** viewport changes are debounced: each re-arms
  `VIDEO_RESIZE_SETTLE` (320 ms) and only the last timer re-opens. Any growth that needs more
  pixels re-opens (smaller stages wait); the new host resumes at the exact picture (near-EOF
  included), restores pause, re-attaches user-loaded subtitle files, applies an explicit Off, and
  re-selects audio/subtitle tracks by description (never raw ids).
- **Update quiescence:** while an update is being applied, `update::is_replacing()` blocks new
  video hosts; a failed apply reopens the gate.
- **Loader:** `LOAD_WITH_ALTERED_SEARCH_PATH`, process isolation and the environment variables are
  hardening, not proof of private dependency search; constraining DLL/plugin search further and
  native dependency audits remain open items (see the runtime task).

Native evidence for these invariants: `12-07-video-vlc-rendering-proof/evidence/remediation-20261208.md`
and the v4 host driver results. Existing keyboard, theme, localization, isolation and native-test
safety contracts still apply; unexecuted gates (physical UHD60, ARM64 hardware, display
correlation, license closure) stay open.

## Scenario: Quick Look video preview / media host integration

### 1. Scope / Trigger

- Trigger: new cross-layer contract (UI ↔ Shell trait ↔ child process ↔ Media Foundation) plus
  new public trait methods. Any change to `Shell::open_video_player`, `video_host.rs` protocol,
  or the frame ring needs this spec kept in sync.
- Applies to `crates/app`: `shell.rs`, `win.rs`, `video_host.rs`, `vlc.rs`, `vlc_runtime.rs`,
  `explorer_preview.rs`, `explorer.rs`, `prefs.rs`, `slider.rs`, `video_positions.rs`, `tests.rs`,
  `assets/vlc/<arch>/payload.zip`, and `tools/xtask`'s `vlc-payload` command.

### 2. Signatures

```rust
// crates/app/src/shell.rs
pub(crate) trait VideoPlayerHandle: Send + 'static {
    fn control(&self, command: VideoCommand);
    fn close(&mut self); // idempotent
}

fn open_video_player(
    &self,
    path: &Path,
    options: VideoOpenOptions,
) -> Result<(Box<dyn VideoPlayerHandle>, flume::Receiver<VideoEvent>), ShellError>;
// Default impl: Err(ShellError::Unsupported)

pub(crate) enum VideoEvent {
    Ready(VideoMeta),
    State { playing: bool, ended: bool, position_ms: u64 },
    Frame { image: Arc<gpui::RenderImage>, position_ms: u64 },
    /// The speed the engine settled on: the only source the controls show.
    Rate(f64),
    /// The engine's audio and subtitle tracks with its own selections (`VideoTrackList`).
    Tracks(VideoTrackList),
    /// The engine refused a track request; playback and the confirmed selection carry on.
    TrackError { subtitle: bool, reason: String },
    Error(String),
}

// VideoCommand also has `SetRate(f64)`, `SelectAudio(i64)`, `SelectSubtitle(Option<i64>)` and
// `AttachSubtitle(PathBuf)`; VideoOpenOptions also has `rate: f64`.

// crates/app/src/vlc_runtime.rs
pub(crate) struct Prepared { pub(crate) dir: PathBuf, /* version, manifest hash, official */ }
pub(crate) fn prepare() -> Result<&'static Prepared, RuntimeError>; // background thread only

// crates/app/src/slider.rs
pub(crate) type OnRelease = Rc<dyn Fn(&mut Window, &mut App)>;
pub(crate) fn slider(fraction, dragging, on_slide) -> impl IntoElement + Styled; // release = no-op
pub(crate) fn slider_with_release(fraction, dragging, on_slide, on_release) -> ...;
```

### 3. Contracts

- **Thread rule**: `Shell::open_video_player` is called on a spawned background thread, never the
  UI thread (same as `video_thumbnail`). Fakes in `tests.rs` must `assert!(!arke_core::fs::is_ui_thread())`.
- **Host process**: `arke.exe --video-host` (`video_host::run`). Parent↔child speak JSON lines on
  stdin/stdout (`Command`/`Event`, serde default field names, snake_case fields). First command is
  `Open` carrying the shared-memory section name; a second `Open` is ignored. The wire protocol is
  `PROTOCOL` in `video_host.rs` (currently **4**): 4 added `Command::NextFrame` and
  `Event::Ready { frame_ms }` for frame stepping, so a host and app of different versions refuse
  each other instead of silently mis-stepping.
- **Frame stepping**: `VideoMeta.frame_ms` is the track's frame rate (`VisibleGeometry` num/den),
  then `libvlc_media_player_get_fps`, then 33 ms. `.` pauses (if playing) and sends
  `NextFrame`; `,` pauses and seeks `position_ms − frame_ms`, clamped to `[0, duration_ms]`.
  `Starting` and `Ended` ignore both keys. The UI's remembered seek target (`video_seek_ask`) keeps
  the bar from snapping back to the last reported state.
- **Loop and auto-next are window state**: `Explorer::video_loop` / `video_autoplay_next`, not
  `prefs.rs` (two windows differ, and tests don't leak choices). `VideoSession::ended_handled`
  makes the first `ended` with loop on send exactly one `Seek(0), Play` and show `Playing`; later
  reports are ignored. Loop suppresses auto-next; auto-next scans forward in the current listing
  only (search mode and an in-progress rename opt out) and leaves `Ended` at the last video.
- **Runtime loading**: `vlc.rs::Lib::load` calls `LoadLibraryExW` on `<prepared dir>\libvlc.dll`
  with `LOAD_WITH_ALTERED_SEARCH_PATH`, after checking `libvlc_get_version` against the version the
  application recorded. Never a system VLC, never `PATH`, the current directory or the media's own
  folder. `--video-host` learns the directory through `ARKE_VLC_RUNTIME` (set by `video_host::spawn`);
  a user-supplied runtime comes from `ARKE_VLC_RUNTIME_DIR` and is reported as unofficial.
- **File paths**: `vlc::file_uri` turns a path into the URI libVLC 3.x parses for a subtitle slave:
  `file:///C:/…` with `/` separators, non-ASCII characters raw (the engine reads UTF-8), only `%`,
  `#`, `?`, space and controls percent-encoded. `libvlc_media_new_path` gets the plain path.
- **Isolation flags**: every instance starts with `--ignore-config --no-plugins-cache
  --no-video-title-show --no-sub-autodetect-file --intf=dummy --no-embedded-video --no-video-deco`
  and `VLC_PLUGIN_PATH` pointing at the prepared `plugins/`. A user's VLC settings never apply, and
  Arke alone decides which sidecars load.
- **Shared frames**: `MappedFrames` = header (`write_seq`, `active_slot`, width/height/stride/pts)
  + 2 slots. The engine's output thread locks a slot (the one the reader is *not* on, `idle_slot`),
  libVLC converts/scales/**composites subtitles** into it, and the display callback publishes with
  `publish(slot, width, height, stride, lines, pts)` — writer side, no second copy. Reader: read
  seq (Acquire) → slot → copy row by row at the published stride → re-read seq; retry once, then
  skip. `read_frame` returns `None` until the first publish.
- **Frame size (still an area, now UHD)**: `MAX_W × MAX_H` = 3840 × 2160, `SLOT_LINES` = 2176
  because libVLC pads a picture's height to 16 lines (2160 → 2176) and the slot must address them.
  `fit_size` never scales up, keeps odd sides when the video already fits, and always returns a
  size that `fits`; `slot_fits_pixels(width, lines)` checks the *padded* rows against the slot's
  bytes. `Command::Open` clamps `max_w`/`max_h` to `2..=3840`. `Explorer::video_frame_size` asks
  for the current mode's stage (`look_area`, so theater/fullscreen ask for the window) on both axes;
  `schedule_video_frame_size_refresh` re-arms `VIDEO_RESIZE_SETTLE` (320 ms) on every viewport
  change and only the last timer calls `refresh_video_frame_size`; that re-opens the same file
  (resuming where it was) whenever the settled stage's long side is larger than the open box, which
  is how a 4K display gets a 4K picture instead of an upscaled preview. A mode change cancels the
  timer and refreshes directly; closing Quick Look cancels it too.
- **Timeouts**: local 5 s / UNC 8 s (`OPEN_TIMEOUT`, `OPEN_TIMEOUT_NETWORK`); both 1500 ms under
  `cfg(test)`. Watchdog posts `VideoEvent::Error` if no `Ready` before the deadline. Child EOF
  (crash or exit) posts `Error("the video host stopped")`.
- **Process lifetime**: reuse `thumb_host::end_with_arke(&child, "video")` (Job Object
  `KILL_ON_JOB_CLOSE`). `close()` = drop stdin, kill + wait; `Drop` delegates to `close()`.
- **UI lifecycle**: the single start/stop entry is `Explorer::sync_video_session`; call it from
  `toggle_quick_look`, `handle_preview`, and `set_preview`. A stop clears an in-flight seek drag
  and closes the handle; every `RenderImage` replaced or discarded goes through
  `crate::media::drop_image_later` on the UI thread.
- **Per-frame UI cost (2026-12-11)**: every `VideoEvent::Frame` is a new `ImageId`, so it is a new
  atlas tile and a full-window `cx.notify()`. Three things keep that from dragging the window down:
  (1) `Explorer::look_fills_window` — while the theater/fullscreen card covers the window,
  `list_body` and `render_preview_appearing` are not built, but `#file-list` stays (its focus and
  key handlers) and `MediaCache::keep` keeps the hidden list's wishes so thumbnails are not
  evicted; `keep` is only correct because nothing else in that frame asks for media. (2)
  `consume_video_events` applies a drained batch in one update and builds only the newest frame.
  (3) `DirectXAtlasTextures::push_texture` gives a tile ≥ `BIG_TILE_PIXELS` (1 MP) a texture two
  tiles tall: the frame being replaced is freed before the next is painted, and a one-tile texture
  would be destroyed and recreated for every frame of playback. `drop_image_later` is still the
  only way a frame is let go, and a `VideoView` holds the frame before `live` for one frame so two
  tiles are always in the air. Reverting any of the three is independent of the host protocol.
- **Start is the UI's, not the host's**: Quick Look opens the player with `autoplay: false`. The
  media carries `:start-paused`, so the engine opens the input, decodes the first picture (which is
  what tells `Ready` the picture size) and holds it; the UI answers `Ready` with `Seek(p)` + `Play`
  when the video has a remembered spot `p`, else `Play`. Opening still is what lets a resumed video
  never show its first frames first. A spot remembered from an earlier visit also shows the
  **resume pill** (`ql-video-resume`: "Resumed at 12:34" plus `ql-video-start-over`), which seeks
  to 0:00; it goes on `P`/`K`, a seek, a frame step, a click on the picture, its `Start over`, or
  after `RESUME_PILL` (8 s), and a same-media re-open (`resume_ms`, the stage grew) never sets
  one. Tests of keys and the bar use `FakeShell::video_commands_after_start`, which skips that
  answer.
- **Metadata before a frame**: `media_parse_with_options(PARSE_LOCAL)` gives the duration, the
  picture size and whether there is sound from the file's own headers; `parsed_geometry` reads
  `libvlc_media_tracks_get`. `Ready` uses the parser's answer when it came, else the vout's
  negotiation (a container the parser gives up on still starts). An audio track in a video
  container reports `Ready` with no picture, as before.
- **Track protocol**: `Command::{SelectAudio,SelectSubtitle,AttachSubtitle}` carry **engine ids**
  (opaque, media-scoped, never list indices); `SelectSubtitle` sends `-1` for off.
  `Event::Tracks` is a complete snapshot built from `libvlc_audio_get_track_description` /
  `libvlc_video_get_spu_description` plus the engine's own selected ids, republished whenever an
  `ESAdded`/`ESDeleted`/`ESSelected`/`LengthChanged` event arrives. The UI's check mark and "Off"
  row follow **that snapshot only** — a setter returning 0 is not proof. A refused request becomes
  `Event::TrackError` (nonfatal: picture and sound carry on, a notice is shown).
- **Attaching is confirmed by the engine**: `libvlc_media_player_add_slave` returning 0 means the
  request was taken, not that a track exists — a binary file or a text file with no timing produces
  no subtitle track. `vlc.rs` records the subtitle-track count before the call and `pump` waits
  (bounded, 1.5 s) for it to grow; only then is the user's choice recorded, otherwise
  `Event::TrackError` is emitted. Do not treat the return code as confirmation.
- **Subtitles the user chose outrank discovery**: `vlc.rs` attaches the adjacent sidecars itself at
  `start()` (`video_host::sidecar_subtitles`: the video's exact stem with `.ass`/`.ssa`/`.srt`/
  `.vtt`, either case, then language-tagged files `<stem>.<tag>.srt` and the like — `movie.en.srt`,
  `movie.zh-CN.srt`, `movie.forced.ass`; ranked by `(exact, ASS/SSA→SRT→VTT, tag, name)`, capped
  at 8, no recursion, no download) and stops once a choice exists, so an explicit
  select/off/attach made later is never overwritten. A new media session starts from the
  deterministic default again; no per-file track preference is persisted.
- **Remembered spots (`video_positions.rs`)**: `stop_video_session` is where playback ends, but
  the preview's `VideoView` is gone by the time `set_preview` reaches it (`self.preview.take()`
  runs first), so the stop is read by `Explorer::remember_video_stop`, called at the top of
  `set_preview` AND from `stop_video_session` (close, error). It is keyed on
  `video_session.path`, never on whatever is on screen: once the preview has moved on there is
  nothing to read, and the next video's `Starting`/0 state must not be taken for the one that
  stopped. Keys: absolute path, case-folded, not a server path (`video_positions::key`). A stop
  under `RESUME_MIN_MS` (3 s) or at/after 95% of the length, or with `Ended`, removes the entry
  instead of writing one. `MAX_ITEMS` = 500, oldest `last` dropped first. The file is
  `%APPDATA%\Xarke\video_positions.json` (`FILE_VERSION`, `#[serde(default)]` table, `replace_file`
  atomically, `loaded` guard so a save never clobbers an unread file), never in the settings
  export. `resume_at` returns `None` until the file is read: better from the start than a guess.
  `Ready` clamps the remembered spot against the real `duration_ms` too (the file may have shrunk).
- **Generation guard**: `AppEvent::VideoStarted { generation, path, player }`; a stale generation
  or path closes the new player immediately and drops frames with `drop_image_later`.
- **Prefs**: `crate::prefs::video_volume` (`AtomicU32` f32 bits, default 1.0), `video_muted`
  (`AtomicBool`, default false), `video_last_nonzero` (`AtomicU32` f32 bits, default 0.5) and
  `video_rate` (`AtomicU64` f64 bits, default 1.0, clamped to `VIDEO_RATE_RANGE` 0.25–4.0) are
  session-scoped (no settings.json persistence); they are read at open time and applied live via
  `VideoCommand::{SetVolume,SetMuted,SetRate}`. `set_video_volume` snaps below 0.1% to 0 and above
  99.9% to 1, and every volume at or above `VOLUME_STEP` (5%, one wheel notch) is remembered as
  `video_last_nonzero`: unmuting (`toggle_video_mute`, the M key and the speaker) restores it,
  whether the silence came from a mute or from a drag to 0. **A volume above 0 set while muted
  lifts the mute**: `set_video_volume` sends `SetVolume`, then clears `video_muted` and sends
  `SetMuted(false)` — turning the wheel or the slider up is a request to hear it. A volume of 0
  never lifts a mute. A volume of 0 without a mute is not the mute icon: it shows the speaker with
  no waves and restores the same way.
- **Playback speed**: the host applies `Command::Open.rate` right after `Load` (a speed set
  before the load is reset to 1× by it; opened still, it still lands before the first `Play`; a
  speed the engine refuses logs and leaves the engine's own — never fatal). Media Foundation
  reports 1× as the session starts when a pending speed meets `Play` while playing at the speed
  asked for, and never corrects the report: on `PLAYING` the host re-asks for the remembered
  speed unless `GetPlaybackRate()` already agrees, which yields the true `Rate` echo. The engine
  is the only truth for the controls: `MF_MEDIA_ENGINE_EVENT_RATECHANGE` (and one report right
  after `Ready`) is mapped to `Event::Rate`/`VideoEvent::Rate`, and `VideoView.rate` (seeded from
  the prefs at `VideoView::new`) moves only on that event — the chip and the menu check never
  show an optimistic value. A speed chosen while the host is still opening (`VideoSession.rate`
  differs from `prefs::video_rate()`) is re-sent at `Ready`, before `Seek`/`Play`, so the first
  frame never plays at the old speed. Not promised: pitch-preserving time-stretch; Media
  Foundation's own audio behavior at rates other than 1.0 applies.
- **Video menu**: right-clicking the picture (`ql-video` stage's `on_mouse_down(Right)`, after
  the `Unsupported` early return) or clicking the `ql-video-rate-chip` opens a `RateMenu`
  (`ControlsState.menu`) at the click: a `popup::Single` window (like the text boxes' edit menu)
  with Loop, Auto-next, eight `RATE_PRESETS` (0.25–2, labelled by `format_rate`, `×` = U+00D7),
  the engine's audio/subtitle tracks, Off and Load. Rows carry right-aligned keycaps for keys that
  do the same thing (the Loop row shows `L`); the speed section heading shows `[` `]`. A static,
  non-selectable line `ql-video-frame-step` under the presets labels the frame-step keys (`.` and
  `,`) from `preview.video_frame_step`. Preset rows are found by `debug_selector
  ql-video-rate-<number>`, checked against `VideoView.rate` within `RATE_EPS`. A full-window scrim
  (priority `RATE_MENU_PRIORITY = 10`, over Quick Look's veil) closes it on a left or right press;
  `Explorer::escape` closes the menu first and leaves Quick Look open. While the menu is open
  `controls_are_busy()` is true, so the bar does not fade; closing restarts the idle countdown when
  the pointer is on the picture, or the linger when it is off the card. `stop_video_session` and
  `set_preview` close the menu with the player. The chip always shows the current speed (1×
  included) and `video_controls_size()` includes its `scaled_px(56.)` width plus an `s_2` gap —
  enough for its widest label (`0.25×`, `1.75×`), since the bar's width is fixed before it is laid
  out.
- **Sampled seek**: the seek slider follows the pointer while it is dragged (`scrub_video_to`
  sets `VideoView.position_ms` and notifies on every move), and the picture follows too — but a
  `Seek` is sent at most once per `SEEK_SAMPLE` (100 ms), since every seek flushes the decoder.
  Sampling is paced by the decoder itself: `video_seek_sent` (an `Instant`, owned by `Explorer`
  beside `video_seek_drag`) holds when the last sample went out, and `video_seek_sample` (the
  target it asked for) is only cleared by a `VideoEvent::Frame` that lands within
  `SEEK_LANDED_MS` (1.2 s) of it — so no sample goes out while the previous one still waits for
  its picture, unless `SEEK_SETTLE` (400 ms) passes and the drag moves on regardless. A press on
  the bar goes through `seek_video_to` at once; a drag's release (`flush_video_seek`) clears the
  sampler and sends the exact spot, even inside the sample window. While the bar is held,
  `VideoEvent::State` and `VideoEvent::Frame` positions are ignored, so the player's sampled
  spot never pulls the thumb back under the pointer. Every sample needs an open player
  (`VideoSession.player`); one still starting is seeked when it reports `Ready`.
  **Arrow keys** get their own pacing, because a held key repeats every ~30 ms: `seek_quick_look_video` clamps the target and sends the first `Seek`; while a send is younger than
  `KEY_SEEK_INTERVAL` (150 ms), the target is only recorded (`video_key_seek_pending`) and a
  `KEY_SEEK_TRAIL` (200 ms) task sends the latest one when the repeats stop. The interval is
  paced by `video_key_seek_at` (the last **send**), not by a picture landing: a cheap seek can
  land between two repeats, and clearing the gate on its frame would put the command rate back
  at the keyboard's. A held ← therefore sends a few seeks (each 5 s further back), not one per
  repeat; the picture follows the newest target instead of waiting for a queue to drain.
  **The asked spot**: `seek_video_to` also sets `video_seek_ask`; while that ask is younger than
  `SEEK_TARGET_HOLD` (2 s) and its picture has not landed (`SEEK_LANDED_MS`), state/frame
  positions do not overwrite `VideoView.position_ms`, so a late sample of the old spot cannot
  pull the bar back. The frame image is always replaced. A landed frame, the hold expiring,
  `flush_video_seek`, or `stop_video_session` clears the ask; the same clear covers the arrow
  pending/inflight/flush state. Keep `slider()` for sliders that act on every tick.
- **Controls overlay (`ControlsState`)**: in a landscape card the bar is placed absolutely by
  `controls_placement(stage, video_controls_size(), at)`, where `at` is a share `(x, y)` of the
  room the bar has (stage minus bar, less `s_8` all round); `(0.5, 1.)` is bottom center. `at`
  comes from `ControlsState.dragged` (this session) or `Settings.video_controls_pos` (permille,
  `None` = default), and a drag saves it there. The bar's size is the fixed
  `video_controls_size()`, not a measurement, so placement and clamping need no layout pass.
  **Fading**: `Shown { Visible, Hiding, Hidden }`. The pointer's position decides the countdown:
  off the card starts `CONTROLS_LINGER` (1.5 s); on the picture starts/restarts `CONTROLS_IDLE`
  (2.5 s); on the bar sets `bar_hovered`, which keeps the bar up without a countdown. Any video
  key, slider release or volume interaction restarts the countdown for where the pointer is.
  `controls_are_busy()` holds the bar up while paused, starting or ended, while a slider or the
  bar is dragged, while the menu is open, or while the volume panel is open or fading. When the
  countdown ends the task goes to `Hiding` (a `motion::FAST` fade, or straight to `Hidden` when
  motion is off); `on_hover(true)`, `controls_hovered(true)` or `touch_controls()` brings it back
  at once. `Hidden` draws nothing, so the click that plays or pauses reaches the picture. **Dragging**: the bar's own
  `on_mouse_down` only fires on its empty space (the sliders and buttons `stop_propagation` on
  theirs, children bubbling first); the move and release are tracked on the **stage**, because the
  pointer leaves the small bar at once and an element's `on_mouse_move` only fires while hovered
  on it. `drag` records `(pointer, bar origin)` at the press; a move adds the delta and writes
  `dragged` via `controls_share`, which clamps to the room. A press with `click_count == 2` resets
  to the default and clears the setting. The pill's background is `alpha(overlay(), 0.92)`
  (`pill_on`), letting a little of the picture through; the other pills keep `pill()`.
  **Portrait cards opt out**: the bar sits in the strip under the picture, always drawn, not
  draggable.
- **Volume panel**: the bar has no volume slider (it cost 72 px of width); `ql-video-volume`
  wraps the speaker (`ghost_button` `ql-video-mute`) and, while open or fading, an absolutely
  placed panel (`ql-video-volume-panel`, `scaled_px(28.)` wide) `s_6` above it — or `s_6` below
  it when the bar's top is within `volume_panel_room()` of the stage's top, since the card clips
  overflow; a portrait strip always opens upward. The panel holds a percentage line
  (`ql-video-volume-pct`, shown only while the slider is held) and the vertical
  `slider::volume_slider` (`ql-video-volume-slider`: 0 at the bottom, 1 at the top, press to
  jump, 3 px track, thumb 10 px → 12 px while held). `ControlsState.volume` is a `VolumePanel`:
  hovering the speaker opens it after `VOLUME_OPEN_DELAY` (120 ms); leaving both parts starts
  `VOLUME_CLOSE_DELAY` (250 ms), cancelled by `video_volume_drag` or by coming back over either
  part; the close is `motion::leave` (an inert ghost for `EXIT`, then `closing` false), the open
  is `motion::appear`, both nudged toward or away from the speaker. Reopening during the ghost,
  `begin_hiding_controls` and `stop_video_session` reset the state (dropping the tasks cancels
  them). The wheel over either part is `VOLUME_STEP` per notch (pixel wheels accumulate in
  `VolumePanel.wheel`) and stops propagation. **The wheel over the picture is the volume too**
  (`video_stage_wheel`): one notch is `VOLUME_STEP`, pixel wheels accumulate in
  `ControlsState.stage_wheel`, the change is `VOLUME_STEP`-quantized, stops propagation (the list
  under the veil never scrolls) and shows a percentage pill over the picture's middle
  (`ql-video-volume-osd`, speaker icon and `55%`) for `VOLUME_OSD` (1.2 s); each notch replaces the
  pill and its timer. The icon's waves follow the volume (`Volume` at
  ≥50%, `VolumeLow` below it, `VolumeOff` at 0, `VolumeMute` while muted); a click follows
  `toggle_video_mute`: audible → remember the volume and `SetMuted(true)`; muted or 0 →
  `SetVolume(video_last_nonzero)`, then `SetMuted(false)` only if it was muted (now sent by
  `set_video_volume` itself). No keyboard
  volume keys: Up/Down stay with the list, and M keeps its global meaning.
- **Theater and fullscreen (`LookMode`)**: Quick Look's card is `Normal`, `Theater` or
  `Fullscreen { from_theater }`, a mode of the whole preview (it outlives the item and ends with
  Quick Look). Immersive modes draw the card as the whole viewport (no margin, square corners, no
  shadow, title bar kept, `ql-footer` gone) and `look_area()` uses `look_stage_fill` (viewport −
  `h_bar` − 2 hairlines). In theater the header's title part (`ql-header-drag`: the kind icon and
  the name over its details line) is the window's caption drag area (`WindowControlArea::Drag`,
  the same mechanism as `explorer_topbar::title_drag`): dragging moves the window, a double click
  maximizes/restores, and a maximized window restores as it is dragged. The header's buttons stay
  outside it as siblings (the platform answers with the first caption area under the pointer, so
  an ancestor would take their clicks); the normal card and fullscreen have no caption area.
  Entries: the bar's `ql-video-theater` / `ql-video-fullscreen` buttons
  (icons and tooltips flip with the mode), T and F as picture keys while a video is active, F11 as
  the `ToggleLookFullscreen` action, and a double click on the picture. Fullscreen is the real
  OS fullscreen via `Window::toggle_fullscreen`, restored to the mode it came from; no player is
  reopened, so frames prepared for the window may be upscaled. The picture's single click waits
  `PICTURE_CLICK_DELAY` (300 ms) before playing or pausing so a double click can switch the
  theater instead; a slow double click whose first click already acted takes that back with one
  compensating toggle. Esc unwinds fullscreen, then theater, then closes Quick Look (after the
  speed menu). Closing Quick Look while fullscreen keeps the fading ghost full-bleed, then
  `after_quick_look` sets `look_exit_pending` and `before_render` toggles the window back (the
  close paths may have no window); reopening during the ghost keeps the mode. Tests read
  `Explorer::look_mode` and `Window::is_fullscreen` (the test platform's `window_bounds()` stays
  Windowed). Immersive modes draw no footer, so the header's action row carries
  `ql-header-prev`/`ql-header-next` only there (ChevronRight turned ∓90°, the footer's tooltips):
  the same `look_step` as ↑/↓, disabled at the first and last item; the normal card leaves
  stepping to the footer.
- **The footer's key hints are buttons** (`quick_look_footer`): one button per direction rather
  than one per pair — `↑` previous, `↓` next, `P`/`K` play-pause, `←`/`→` seek 5 s (video) or turn
  pages, `Enter` open, `Esc` close — with `ql-hint-<slug>` ids (`ql-hint-prev`, `ql-hint-next`,
  `ql-hint-play`, `ql-hint-seek-back`, `ql-hint-seek-forward`, `ql-hint-page-prev`,
  `ql-hint-page-next`, `ql-hint-rotate-left`, `ql-hint-rotate-right`, `ql-hint-open`,
  `ql-hint-close`) inside the row `ql-hints`. Rotation hints belong to images and PDFs only:
  `Ctrl+Shift` + the physical `+`/`-` keys turn the picture or page 90° clockwise/counter-clockwise
  as a view state (the file is never written; `Ctrl+` `+`/`-`/`0` stay with zoom). They draw as
  compact glyph buttons (`↻`/`↺`, `h_ctl_sm`, the chord in the tooltip), so a PDF keeps both them
  and the page hints on a 1200 px card. A click calls the
  same function its key calls (`look_step`, `look_open`, `close_quick_look`,
  `toggle_video_playback`, `seek_quick_look_video(±SEEK_STEP_MS)`, `turn_pdf_page`,
  `rotate_look(±)`), never a
  synthetic key, so both share one set of guards: previous at the first item and next at the last
  are disabled, and a disabled hint has no listener. The row is fitted by measuring label widths
  (`top_bar::text_width`): the four base hints are drawn when the card is at least
  `look_hints_min_w()` and fit beside the position and its step buttons, the preview's own hints
  follow in order (play, seek, pages, rotate) only while they still fit, and nothing is drawn
  rather than clipped. Immersive modes have no footer, so the hints exist only in the normal card.

### 4. Validation & Error Matrix

| Condition                                   | Result                                                        |
| ------------------------------------------- | ------------------------------------------------------------- |
| `open_video_player` on UI thread            | test fake panics; production must never do it                  |
| host exe fails to spawn / no pipes          | `Err(ShellError::Host(..))` → `VideoUiState::Unsupported` pill |
| file cannot be decoded (engine `EncounteredError`) | `Event::Error` → notice over poster, session stopped, no retry |
| no runtime payload in this build            | Quick Look's "this build has no video engine" notice, no retry |
| runtime cache damaged (byte or file gone)   | re-hashed before use, fails, is rebuilt from the payload |
| two Arke start at once on a cold cache      | one unpacks under the identity lock, the other verifies it |
| track request refused by the engine         | `Event::TrackError`, picture/sound/selection unchanged |
| subtitle file that is not a subtitle        | `add_slave` returns 0 but no track appears: after 1.5 s the attach is refused (`TrackError`), the notice shows, playback continues |
| audio track in a video container            | `Ready` with no picture; controls work, no `0 × 0` row |
| host never sends `Ready` before timeout     | watchdog `Error` after 5 s (8 s UNC), no retry                 |
| host crashes / pipe closes                  | reader EOF → `Error("the video host stopped")`                 |
| second `Open` while playing                 | ignored (host keeps the current file)                          |
| video fell back to `Unsupported` (still `PreviewBody::Video`) and QL reopened | no player started (`video_target` refuses `Unsupported`); the notice and poster stay |
| audio-only stream                           | plays; `Ready` reported; no `0 × 0` dimensions row             |
| `video_positions.json` missing / broken / another `version` | empty table (warn for broken); next save replaces it |
| remembered spot ≥ new `duration_ms − 3 s`  | ignored, starts from 0                                       |
| pointer off the card 1.5 s while playing | controls fade to `Hidden`; a click on the picture plays/pauses and shows them |
| pointer on the picture 2.5 s while playing | controls fade to `Hidden` too; moving the pointer brings them back |
| pointer on the controls bar               | the bar stays up while hovered; leaving restarts idle/linger |
| pointer off the card while paused / dragging / menu open / volume open | controls stay |
| bar dragged past the stage's edge         | clamped to the room (`s_8` inside the stage)                  |
| double click on the bar's empty space     | back to bottom center, `video_controls_pos = None`            |
| volume dragged to 0                       | volume 0, unmuted, `VolumeOff`; the speaker restores `video_last_nonzero` |
| pointer off the speaker and the panel 250 ms | the panel closes; a held slider or a mute click never closes it |
| bar near the stage's top                  | the volume panel opens below the speaker instead              |
| T / double click on the picture           | the theater card: the whole window, title bar kept, key hints gone; again gives it back |
| drag the theater header / double click it | the window moves with the pointer (a maximized one restores and moves); a double click maximizes/restores; the buttons keep their clicks |
| F11 / F / the fullscreen button           | real fullscreen; coming back lands on normal or theater, wherever it started |
| Esc in fullscreen / theater               | out one level per press; a third Esc closes Quick Look; a fullscreen no preview owns (left behind by another tab) is left by Esc too, and F11 outside Quick Look does the same |
| Quick Look closed while fullscreen        | the ghost stays full-bleed, then the window leaves fullscreen |
| `SetPlaybackRate` refused or corrected    | plays at the engine's speed; the `Rate` report shows it       |
| speed menu open + Esc                     | the menu closes; Quick Look stays (a second Esc closes it)    |

### 5. Good/Base/Bad Cases

- Good: Space on `clip.mp4` → one host spawn on a background thread (opened still) → `Ready` →
  the UI sends `Seek(p)` + `Play` if a spot is remembered, else `Play` → ≤30 fps frames → Esc
  remembers where it stopped and kills the host synchronously; a drag of the seek bar samples a
  `Seek` every 150 ms while the picture follows, and the release lands the exact spot.
- Base: QL opens on a video whose poster is still loading; the player's first event converts the
  `Loading` body to `Video` without losing the poster.
- Bad: constructing `win_video::Player` with the COM guard as the first field (shutdown before the
  engine releases), or calling `open_video_player` from `cx.spawn` on the foreground executor.

### 6. Tests Required

| Test | Assertion point |
| ---- | --------------- |
| `tests_preview_video::quick_look_starts_a_player_for_the_video` | one open recorded, `autoplay == false` (opened still), prefs carried, FakeShell on background thread |
| `tests_preview_video::a_video_resumes_where_it_stopped` / `a_finished_video_starts_over` / `a_barely_started_video_starts_over` / `stepping_away_records_the_position` / `a_spot_past_the_end_of_a_shorter_file_is_ignored` | `Ready` answered `[Seek(60_000), Play]` vs `[Play]`; 95%/3 s rules; a step away records; the real duration clamps the spot |
| `tests_preview_video::a_resumed_video_says_so_and_can_start_over` / `the_resume_pill_goes_when_playback_moves` / `the_resume_pill_times_out` / `a_video_from_the_start_has_no_resume_pill` / `a_resize_reopen_drops_the_resume_pill` | the pill over a remembered spot, its `Start over` sending `Seek(0)`, dismissal on play/pause and on a click, the 8 s timeout, none from the start and none after a same-media re-open |
| `video_positions::tests::*` | key folding + remote refusal; 3 s / 95% / `ended` forget (and drop a stale entry); 500-item LRU; round-trip, BOM, bad JSON, foreign `version`, save→load |
| `p_and_k_play_and_pause_the_video` / `m_toggles_the_mute...` | `VideoCommand::Play/Pause` order; M mutes with `SetMuted(true)` and restores with `SetVolume(last)`, then `SetMuted(false)`; case-insensitive keys |
| `arrow_keys_seek_within_the_video` | distinct taps (each past `KEY_SEEK_INTERVAL`) each send a `Seek` clamped to `[0, duration]`; cursor unchanged |
| `rapid_arrow_seeks_coalesce_into_the_last_target` | a burst of ←/→ sends one `Seek` for the first and the newest target; the trail sends the final one; pending/inflight cleared |
| `the_bar_keeps_the_asked_spot_until_its_picture_lands` | an old `State`/`Frame` after a seek leaves `position_ms` at the asked spot; a frame on it clears the ask; the picture still changes |
| `dragging_the_seek_bar_seeks_the_picture` | the press seeks at once; a move inside `SEEK_SAMPLE` moves the time only; a sample still waiting for its picture holds the next one; its frame (on target) releases it; the release sends the exact spot and clears the sampler |
| `closing_quick_look_stops_the_player_at_once` / `switching_items_stops_the_played_video` | `close` observed once; stale frames dropped later |
| `a_damaged_video_shows_the_unsupported_notice` / `a_player_that_cannot_start_is_not_retried` / `a_failure_before_the_first_frame_keeps_the_video_state` | the body stays `Video` with `Unsupported` (poster and notice, not an icon); no second open; reopening Quick Look starts nothing |
| `video_host::tests::a_host_plays_a_file` / `a_crashing_host_is_reported` / `a_host_that_never_opens_is_given_up_on` | end-to-end protocol, EOF classification, watchdog timing (player handle kept alive!) |
| `video_host::tests::a_frame_read_while_it_is_replaced_is_never_half_written` | ring seq guard: never a torn frame |
| `video_host::tests::frames_fit_the_stage_without_upscaling` / `a_portrait_frame_keeps_its_height` / `fit_size_never_exceeds_the_slot` | `fit_size` never upscales, keeps 9:16, and the result always `fits` (exhaustive grid) |
| `video_host::tests::a_portrait_frame_fits_a_slot` | a 1080 × 1920 frame writes and reads back; one over the area is refused without disturbing the last frame |
| `tests_preview_video::a_portrait_video_gets_a_tall_card` / `a_landscape_video_gets_a_card_that_follows_the_picture` / `stepping_between_portrait_and_landscape_resizes_the_card` | `max_w == max_h` (the long side); the card is tall only after `Ready` with a portrait size (the controls sit in a strip under the picture); a landscape card is fitted to the picture after `Ready` (its stage keeps 16:9, the plain card's extra width or height gone, the controls still float); pictures keep the plain card |
| `tests_preview_video::a_resize_burst_reopens_once_when_it_settles` / `closing_quick_look_cancels_a_pending_resize` | a burst of viewport changes opens nothing until 320 ms after the last; then exactly one re-open for the settled box; closing cancels the timer |
| `tests_preview_video::the_controls_fade_when_the_pointer_leaves` / `controls_hide_while_the_pointer_rests_on_the_picture` / `the_bar_keeps_the_controls_visible` / `a_paused_video_keeps_the_controls_when_idle` / `dragging_the_seek_bar_keeps_the_controls` / `a_key_brings_the_controls_back` | linger then gone off the card; idle then gone on the picture; a hovered bar or pause holds them; a real hold on the seek bar / a key keeps or brings them back |
| `video_host::tests::track_messages_round_trip` | track snapshots, `SelectSubtitle { id: -1 }` (off) and a CJK UNC subtitle path survive the pipe |
| `video_host::tests::sidecars_are_the_videos_own_stem` / `language_tagged_sidecars_follow_the_exact_stem` / `sidecar_lists_are_capped` | exact stem first (`ASS`/`SSA` before `SRT` before `VTT`), then `<stem>.<tag>` ones ranked by extension and tag, empty tags and other stems left out, at most 8, nothing from another folder |
| `vlc_runtime::tests::a_payload_cannot_write_outside_its_directory` | traversal, absolute/UNC, backslash, alternate-stream and root-escaping names are refused |
| `vlc_runtime::tests::a_damaged_runtime_fails_verification_and_is_rebuilt` | one changed byte or a missing file fails verification |
| `vlc_runtime::tests::two_processes_publish_one_runtime` | four processes: exactly one `prepared=true`, one identity directory, no staging left, one lease each |
| `vlc_runtime::tests::the_cache_identity_changes_with_the_payload` | another version/architecture/file set gets another directory |
| `tests_preview_video::the_subtitle_chip_follows_the_engines_selection` | the chip is in the fixed-width bar and follows `VideoEvent::Tracks` |
| `tests_preview_video::choosing_an_audio_track_waits_for_the_engine` | the engine id is sent, no optimistic check mark, the check moves on the snapshot |
| `tests_preview_video::subtitles_can_be_turned_off_and_a_refused_one_is_a_notice` | `SelectSubtitle(None)`, the picture keeps playing, a refused subtitle is a notice |
| `tests_preview_video::the_controls_can_be_dragged_out_of_the_way` / `a_dragged_bar_stays_inside_the_stage` / `a_dragged_bar_stays_where_it_was_put` / `a_double_click_puts_the_bar_back` / `a_portrait_video_keeps_its_controls` | the fixed size is the drawn size; the handle drags, clamps to the room, is remembered across close/open, resets on a double click; portrait never fades |
| `tests_preview_video::hovering_the_speaker_opens_the_volume_panel_above_it` / `dragging_the_volume_slider_keeps_the_panel_open` / `the_volume_panel_drops_below_a_bar_at_the_stages_top` | 120 ms hover opens a 28 px panel 6 px from the speaker (centered, above it), leaving closes after 250 ms + fade, a held slider survives the linger, a bar at the stage's top makes the panel drop below |
| `tests_preview_video::clicking_the_speaker_mutes_and_restores_the_volume` / `dragging_to_zero_and_clicking_brings_the_volume_back` / `wheel_on_the_speaker_turns_the_volume_by_five_percent` | `SetMuted(true)` then `SetVolume(last)` + `SetMuted(false)`; 0 is silence without a mute and the speaker restores the last audible volume; one wheel notch is 5% |
| `tests_preview_video::wheel_over_the_picture_turns_the_volume` / `raising_the_volume_lifts_the_mute` | 5% a notch, pixel fractions accumulate, `ql-video-volume-osd` drawn then gone, the list does not move; a notch up while muted sends `[SetVolume, SetMuted(false)]` and clears the pref |
| `tests_preview_video::t_fills_the_window_and_gives_the_card_back` / `f_and_f11_toggle_the_system_fullscreen` / `the_mode_buttons_toggle_theater_and_fullscreen` / `escape_unwinds_fullscreen_then_theater` / `double_click_switches_theater_without_playing_or_pausing` / `closing_quick_look_in_fullscreen_leaves_it` / `theater_header_drags_the_window` / `the_header_steps_items_in_immersive_modes` | the card becomes the viewport with no `ql-footer`; `is_fullscreen` follows F/F11/buttons and returns to the entry mode; Esc unwinds fullscreen, theater, close; a double click switches theater with no net play/pause, a single click acts after 300 ms; closing while fullscreen leaves it after the ghost; the header's drag area replaces the static one in theater only, spans the bar's height up to Open, and fullscreen has none; theater and fullscreen carry `ql-header-prev`/`next` (dead at the ends), the normal card has none |
| `settings::tests::video_controls_pos_round_trips` | `Some([500, 1000])` through save/load and export; a file from before has `None` |
| `video_host::tests::set_rate_round_trips` | `Command::SetRate` / `Event::Rate` / `Open.rate` serde round-trip |
| `tests_preview_video::right_click_shows_the_speed_menu` | eight speed presets, current speed checked, right-click on the picture opens a popup window of its own |
| `tests_preview_video::the_video_menu_labels_its_keys` | the Loop row shows `L`, the speed heading shows `[` `]`, and the static frame-step line (`ql-video-frame-step`) shows `.` and `,` |
| `tests_preview_video::choosing_a_speed_sends_it_and_is_kept` | `SetRate` sent, prefs kept, menu closed, chip moves only on `VideoEvent::Rate`, next open carries `options.rate` |
| `tests_preview_video::changing_speed_while_starting` | speed chosen before `Ready` precedes `Play` (at `Ready`, before Seek/Play) |
| `tests_preview_video::rate_event_moves_check_and_chip` | the engine's report moves the chip and the menu check; prefs untouched |
| `tests_preview_video::escape_closes_the_menu_first` | Esc closes the menu only; Quick Look and its player stay |
| `tests_preview_video::a_press_beside_the_menu_closes_it` | the scrim (priority 10) takes the press over Quick Look's veil: the menu closes, the card stays, nothing plays or pauses |
| `tests_preview_video::unsupported_video_has_no_speed_menu` | no popup, no rows over the notice |
| `tests_preview_video::a_portrait_video_takes_a_speed` / `the_chip_opens_the_menu` | portrait picture right-click works, the chip sits in the strip and opens the menu without playing/pausing |
| `tests_quick_look::footer_hints_step_and_open` / `footer_hint_close_closes_quick_look` / `footer_hints_turn_pdf_pages` / `footer_hints_fit_beside_the_position`, `tests_preview_video::footer_hints_play_and_seek` | hint clicks step the list (previous disabled at the first item), open and close, turn PDF pages, play/pause and seek ±5 s; keys keep working after a click and the list never moves; the hints end left of the position, and a card below `look_hints_min_w()` draws none |
| `tests_quick_look::ctrl_shift_turns_the_picture` / `ctrl_shift_turns_the_pdf_and_page_turns_keep_it`, `media::rotate_tests::*`, `win_pdf::tests::a_quarter_turn_swaps_the_page_box` / `a_page_that_is_already_rotated_keeps_its_box` | `Ctrl+Shift+=`/`-` and the compact hints turn image/PDF pixels and boxes 90° each press, PDF text geometry follows in degrees, page turns keep the document rotation, and `Ctrl+=`/`-` still zoom |
| `explorer_preview::rate_tests::*` | `format_rate` labels 0.5×–2×, engine-tweaked floats read as the chosen speed |

### 7. Wrong vs Correct

#### Wrong

```rust
// 1. Loading `libvlc.dll` by bare name: Windows would find a system VLC, PATH, or the media's own
//    folder first, and a mismatched runtime would be driven by this build's protocol.
let lib = LoadLibraryW(w!("libvlc.dll"))?;

// 2. Copying the picture out of the engine's buffer into another buffer before publishing it:
//    the vout already wrote the slot the UI reads; a second full-frame copy per frame at 4K costs
//    ~2 ms of a 16.7 ms budget for nothing.
let frame = frames.read_frame()?; frames.write_frame(.., &frame.bgra);

// 3. Trusting a setter's return code as the selection the UI shows.
player.control(VideoCommand::SelectSubtitle(Some(id)));
view.selected = Some(id); // the engine may have refused it

// 4. Trimming a plugin folder as "visual effects" without a picture comparison.
//    Dropping `video_filter` removes `libblend`, and subtitles silently stop being drawn.
```

#### Correct

```rust
// 1. An explicit directory, verified against the identity the application recorded.
let (lib, version) = Lib::load(&prepared.dir)?;
// ...
let instance = libvlc_new(argv, "--ignore-config", "--no-plugins-cache", …);

// 2. The engine writes the slot; the display callback only publishes it.
unsafe { vmem_lock(shared, planes) };   // idle slot
// libVLC converts, scales and blends the subtitle into it
unsafe { vmem_display(shared, picture) }; // publish(slot, w, h, stride, lines, pts)

// 3. The snapshot is the truth; a refusal is a notice.
emit(Event::Tracks { audio, subtitles, .. });  // from the engine's descriptions
emit(Event::TrackError { kind, reason });      // the request failed, nothing changed

// 4. Keep `video_filter` (its `libblend` composites subpictures) and compare frames from the
//    trimmed and full runtimes before shipping a smaller payload.
```

## Conventions from this feature

- **Host-side test double**: `#[cfg(test)] use fake::Player;` in `video_host.rs` keeps the same
  `open/command/pump/idle` surface as `win_video::Player`; the out-of-process path is exercised by
  spawning the test binary itself (`video_host::tests::host_child`, `#[ignore]`d, selected with
  `--exact --ignored` and `ARKE_VIDEO_HOST_CHILD=1`).
- **FakeShell fixtures by file name**: `unavailable*` → `Err(ShellError::Host(..))`, `broken*` →
  degraded result, anything else plays; mirror this for any new media fake.
- **Quick Look card shape**: `explorer_preview::look_card_for(viewport, fit)` shapes the card around
  a video's reported picture (`video_fit`: `Video` body, `meta.width/height > 0`); everything else,
  and the time before `VideoEvent::Ready`, takes the plain card. A portrait card is as tall as the
  plain one, the picture's width plus `pdf_pad()` on both sides, floored at `look_hints_min_w()`
  (the key hints' width, which also fits the controls), capped at the plain width. A landscape or
  square picture is fitted (`fit_rect`) in the **plain** stage and `h_bar + h_ctx + 2` hairlines are
  added back, so its card is the fitted width (same floor and cap) with the fitted height plus those
  bars. `look_stage_for` turns that size into the stage and normal-mode `look_area()` uses it, so the
  floating controls (`controls_placement`) and later frame boxes use the room actually drawn; the
  first `Open` is sent before the size is known, still with the plain stage's long side on both axes
  (`video_frame_size`), and `refresh_video_frame_size` re-opens only when the stage grows. A picture
  narrower than the floor keeps a side margin; it is never cropped (`ObjectFit::Contain`). The size
  switches on the frame after `Ready` with no animation. In a portrait card the stage is a column:
  the picture (`ql-video-picture`, `flex_1`) over a strip of `video_bar_room()` holding the controls
  (`ql-video-bar`); a landscape, square or plain card keeps `floating()`. `video_bar_room()` is the
  one number both the card width and the stage layout use — change it in one place. Pills share their
  style through `pill()`; `floating()` is `pill()` plus absolute placement at the stage's bottom. The
  video controls in a plain card are the exception: placed and draggable (`Controls overlay` above),
  not `floating()`.
- **Windows interop lints**: workspace lints deny `undocumented_unsafe_blocks`; use `&raw mut` /
  `&raw const` for out-pointers, `.cast_signed()` for `u32 → i32` FFI casts, and keep
  `#[allow(.., reason = "..")]` attributes justified.
