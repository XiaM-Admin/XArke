//! GPUI tests for Quick Look's video: the player it starts for a video, what the player reports
//! (metadata, states, frames), the keys that drive it, and the fallbacks when it can't play.

use super::*;
use crate::explorer::{LookMode, PreviewBody, VideoUiState};
use crate::shell::{VideoCommand, VideoEvent, VideoMeta};
use gpui::{
    Bounds, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, Pixels, RenderImage, ScrollDelta,
    ScrollEvent, point, px,
};

/// The video volume and mute are shared by the whole process (tests run side by side): the tests
/// that set or read them take turns, as the thumb host tests do for their host.
static VIDEO_PREFS: Mutex<()> = Mutex::new(());

fn previewed(v: &Explorer) -> bool {
    v.preview
        .as_ref()
        .is_some_and(|p| !matches!(p.body, PreviewBody::Loading(_)))
}

/// What the player reports about the file once it is open.
fn meta(duration_ms: u64) -> VideoMeta {
    VideoMeta {
        duration_ms,
        width: 1280,
        height: 720,
        has_audio: true,
        frame_ms: 33,
    }
}

fn video_state(v: &Explorer) -> Option<VideoUiState> {
    match v.preview.as_ref().map(|p| &p.body) {
        Some(PreviewBody::Video(view)) => Some(view.state),
        _ => None,
    }
}

fn video_position(v: &Explorer) -> Option<u64> {
    match v.preview.as_ref().map(|p| &p.body) {
        Some(PreviewBody::Video(view)) => Some(view.position_ms),
        _ => None,
    }
}

/// What the player on screen reported about the file, once it has.
fn video_meta(v: &Explorer) -> Option<VideoMeta> {
    match v.preview.as_ref().map(|p| &p.body) {
        Some(PreviewBody::Video(view)) => view.meta,
        _ => None,
    }
}

/// The pictures the video on screen has: Windows' frame of the file, then the player's latest one.
struct Frames {
    poster: Option<Arc<RenderImage>>,
    live: Option<Arc<RenderImage>>,
}

fn video_frames(v: &Explorer) -> Option<Frames> {
    match v.preview.as_ref().map(|p| &p.body) {
        Some(PreviewBody::Video(view)) => Some(Frames {
            poster: view.poster.clone(),
            live: view.live.clone(),
        }),
        _ => None,
    }
}

/// A folder at `C:\clips` with `entries`, in a window with room for Quick Look.
fn folder(
    entries: Vec<Entry>,
    cx: &mut TestAppContext,
) -> (Entity<Explorer>, &mut VisualTestContext, Arc<FakeShell>) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\clips", entries);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\clips");
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    wait_until(cx, &view, "the folder", loaded(r"C:\clips"));
    (view, cx, shell)
}

/// Quick Look open on the folder's only video, with it on screen and its player running.
fn playing<'a>(
    name: &str,
    cx: &'a mut TestAppContext,
) -> (Entity<Explorer>, &'a mut VisualTestContext, Arc<FakeShell>) {
    let (view, cx, shell) = folder(vec![file(name, 4096)], cx);
    cx.simulate_keystrokes("down space");
    wait_until(cx, &view, "the video player", |v| {
        v.video_player_ready_for_test() && video_state(v).is_some()
    });
    (view, cx, shell)
}

/// The same, with files named for the keys the video takes: P, K and M must not type to them.
fn playing_with_typeahead_decoys(
    cx: &mut TestAppContext,
) -> (Entity<Explorer>, &mut VisualTestContext, Arc<FakeShell>) {
    let (view, cx, shell) = folder(
        vec![
            file("clip.mp4", 4096),
            file("mango.txt", 5),
            file("piano.txt", 5),
        ],
        cx,
    );
    cx.simulate_keystrokes("down space");
    wait_until(cx, &view, "the video player", |v| {
        v.video_player_ready_for_test() && video_state(v).is_some()
    });
    (view, cx, shell)
}

/// Space on a video starts exactly one player, with the volume and mute last used, and what the
/// player reports is what Quick Look shows.
#[gpui::test]
fn quick_look_starts_a_player_for_the_video(cx: &mut TestAppContext) {
    let _prefs = VIDEO_PREFS.lock();
    crate::prefs::set_video_volume(0.25);
    crate::prefs::set_video_muted(true);
    let (view, cx, shell) = folder(vec![file("clip.mp4", 4096)], cx);
    cx.simulate_keystrokes("down space");
    wait_until(
        cx,
        &view,
        "the player",
        Explorer::video_player_ready_for_test,
    );
    let opens = shell.video_opens.lock().clone();
    assert_eq!(opens.len(), 1, "one player for Quick Look: {opens:?}");
    let (path, options) = &opens[0];
    assert_eq!(path, &PathBuf::from(r"C:\clips\clip.mp4"));
    assert!(
        !options.autoplay,
        "opened still: Quick Look starts it at Ready, where it stopped last time"
    );
    assert_eq!(options.volume, 0.25, "the volume last used");
    assert!(options.muted, "the mute last chosen");
    assert!(
        options.max_w > 0 && options.max_h > 0,
        "a stage to fit the frames to: {options:?}"
    );

    shell.send_video(VideoEvent::Ready(meta(90_000)));
    wait_until(cx, &view, "playback", |v| {
        video_state(v) == Some(VideoUiState::Playing)
    });
    assert_eq!(
        view.update(cx, |v, _| video_meta(v)),
        Some(meta(90_000)),
        "the file's own size and length"
    );
    let rows = view.update(cx, |v, _| v.preview_info_for_test());
    let row = |label: String| {
        rows.iter()
            .find(|(l, _)| *l == label)
            .map(|(_, value)| value.clone())
    };
    assert_eq!(
        row(t!("preview.dimensions").to_string()),
        Some(String::from("1280 × 720"))
    );
    assert_eq!(
        row(t!("preview.duration").to_string()),
        Some(String::from("01:30"))
    );

    // Back to what the other tests expect.
    crate::prefs::set_video_volume(1.0);
    crate::prefs::set_video_muted(false);
}

/// The side pane shows Windows' still frame and the details, and never starts a player: only
/// Quick Look plays.
#[gpui::test]
fn the_side_pane_shows_the_video_without_playing_it(cx: &mut TestAppContext) {
    let (view, cx, shell) = folder(vec![file("clip.mp4", 4096)], cx);
    view.update(cx, |v, cx| {
        v.preview_pane = true;
        cx.notify();
    });
    cx.simulate_keystrokes("down");
    wait_until(cx, &view, "Windows' frame", |v| {
        video_frames(v).is_some_and(|frames| frames.poster.is_some())
    });
    cx.run_until_parked();
    assert!(shell.video_opens.lock().is_empty(), "the pane never plays");
    assert!(view.update(cx, |v, _| v.video_session.is_none()));
    assert_eq!(
        view.update(cx, |v, _| video_state(v)),
        Some(VideoUiState::Starting)
    );
    let frames = view.update(cx, |v, _| video_frames(v)).expect("a video");
    assert!(frames.poster.is_some(), "the still frame");
    assert!(frames.live.is_none(), "no played frame");
    assert!(
        view.update(cx, |v, _| video_meta(v)).is_none(),
        "nothing reported yet"
    );
    // Only what the player reports is the video's size and length: the still has neither.
    let rows = view.update(cx, |v, _| v.preview_info_for_test());
    let dimensions = t!("preview.dimensions").to_string();
    let duration = t!("preview.duration").to_string();
    assert!(
        !rows
            .iter()
            .any(|(label, _)| *label == dimensions || *label == duration),
        "{rows:?}"
    );
}

/// The player's frames take the stage over from Windows' still, and each replaces the one before.
#[gpui::test]
fn the_first_frame_replaces_the_poster(cx: &mut TestAppContext) {
    let (view, cx, shell) = playing("clip.mp4", cx);
    wait_until(cx, &view, "Windows' frame", |v| {
        video_frames(v).is_some_and(|frames| frames.poster.is_some())
    });
    assert!(
        view.update(cx, |v, _| video_frames(v).unwrap().live)
            .is_none()
    );

    let first = crate::media::bgra_to_render_image(4, 2, vec![0x40; 32]).expect("a frame");
    shell.send_video(VideoEvent::Frame {
        image: Arc::clone(&first),
        position_ms: 1_500,
    });
    wait_until(cx, &view, "the played frame", |v| {
        video_frames(v).is_some_and(|frames| frames.live.is_some())
    });
    assert_eq!(view.update(cx, |v, _| video_position(v)), Some(1_500));
    let live = view
        .update(cx, |v, _| video_frames(v).unwrap().live)
        .expect("the played frame");
    assert!(
        Arc::ptr_eq(&live, &first),
        "the frame the player sent is the one shown"
    );
    assert!(
        view.update(cx, |v, _| video_frames(v).unwrap().poster)
            .is_some(),
        "the still is kept for the pane"
    );
    // Drawn: the frame went to the window's atlas.
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(
        cx.update(|window, _| window.has_image_atlas_entry(&live)),
        "the played frame is what the stage draws"
    );

    let second = crate::media::bgra_to_render_image(2, 2, vec![0x80; 16]).expect("a frame");
    shell.send_video(VideoEvent::Frame {
        image: Arc::clone(&second),
        position_ms: 2_000,
    });
    wait_until(cx, &view, "the next frame", |v| {
        video_frames(v)
            .is_some_and(|frames| frames.live.is_some_and(|live| Arc::ptr_eq(&live, &second)))
    });
    assert_eq!(view.update(cx, |v, _| video_position(v)), Some(2_000));
}

/// P and K play and pause (never the list's typeahead), the player's state events show where
/// playback is, and at the end P starts it over from the beginning.
#[gpui::test]
fn p_and_k_play_and_pause_the_video(cx: &mut TestAppContext) {
    let (view, cx, shell) = playing_with_typeahead_decoys(cx);
    shell.send_video(VideoEvent::Ready(meta(90_000)));
    wait_until(cx, &view, "playing", |v| {
        video_state(v) == Some(VideoUiState::Playing)
    });

    // P pauses; "piano.txt" stays unselected.
    cx.simulate_keystrokes("p");
    assert_eq!(shell.video_commands_after_start(), [VideoCommand::Pause]);
    assert_eq!(
        view.update(cx, |v, _| video_state(v)),
        Some(VideoUiState::Paused)
    );
    assert_eq!(
        view.update(cx, |v, _| selected_name(v)),
        Some(String::from("clip.mp4")),
        "the key is not typeahead"
    );
    assert!(view.update(cx, |v, _| v.quick_look));

    // K plays it again; the capital works the same.
    cx.simulate_keystrokes("K");
    assert_eq!(
        shell.video_commands_after_start(),
        [VideoCommand::Pause, VideoCommand::Play]
    );
    assert_eq!(
        view.update(cx, |v, _| video_state(v)),
        Some(VideoUiState::Playing)
    );

    // The player is paused where it is.
    shell.send_video(VideoEvent::State {
        playing: false,
        ended: false,
        position_ms: 4_000,
    });
    wait_until(cx, &view, "paused", |v| {
        video_state(v) == Some(VideoUiState::Paused)
    });
    assert_eq!(view.update(cx, |v, _| video_position(v)), Some(4_000));

    // Every frame showed: the last one stays, and P plays again from the start.
    shell.send_video(VideoEvent::State {
        playing: false,
        ended: true,
        position_ms: 90_000,
    });
    wait_until(cx, &view, "ended", |v| {
        video_state(v) == Some(VideoUiState::Ended)
    });
    cx.simulate_keystrokes("p");
    assert_eq!(
        shell.video_commands_after_start(),
        [
            VideoCommand::Pause,
            VideoCommand::Play,
            VideoCommand::Seek(0),
            VideoCommand::Play,
        ]
    );
    assert_eq!(view.update(cx, |v, _| video_position(v)), Some(0));
    assert_eq!(
        view.update(cx, |v, _| video_state(v)),
        Some(VideoUiState::Playing)
    );
}

/// M mutes, remembering the volume; pressing it again brings that volume back unmuted, and the
/// choice is kept for the videos after.
#[gpui::test]
fn m_toggles_the_mute_the_next_video_inherits(cx: &mut TestAppContext) {
    let _prefs = VIDEO_PREFS.lock();
    crate::prefs::set_video_volume(0.7);
    crate::prefs::set_video_muted(false);
    let (view, cx, shell) = playing_with_typeahead_decoys(cx);
    cx.simulate_keystrokes("m");
    assert!(crate::prefs::video_muted());
    assert_eq!(shell.video_commands(), [VideoCommand::SetMuted(true)]);
    assert_eq!(
        view.update(cx, |v, _| selected_name(v)),
        Some(String::from("clip.mp4")),
        "the key is not typeahead"
    );
    cx.simulate_keystrokes("M");
    assert!(!crate::prefs::video_muted());
    assert!(
        (crate::prefs::video_volume() - 0.7).abs() < 1e-6,
        "the volume it was muted at comes back"
    );
    assert_eq!(
        shell.video_commands(),
        [
            VideoCommand::SetMuted(true),
            VideoCommand::SetVolume(0.7),
            VideoCommand::SetMuted(false),
        ]
    );
    // Back to what the other tests expect.
    crate::prefs::set_video_volume(1.0);
    crate::prefs::set_video_muted(false);
}

/// ← and → seek five seconds at a time within the video, stopping at its ends, and never move the
/// list's cursor.
#[gpui::test]
fn arrow_keys_seek_within_the_video(cx: &mut TestAppContext) {
    let _prefs = VIDEO_PREFS.lock();
    crate::prefs::set_video_rate(1.0);
    let (view, cx, shell) = playing_with_typeahead_decoys(cx);
    shell.send_video(VideoEvent::Ready(meta(12_000)));
    wait_until(cx, &view, "playing", |v| {
        video_state(v) == Some(VideoUiState::Playing)
    });
    shell.send_video(VideoEvent::State {
        playing: true,
        ended: false,
        position_ms: 5_000,
    });
    wait_until(cx, &view, "where it is", |v| {
        video_position(v) == Some(5_000)
    });

    // Distinct taps, each past the keyboard sample window: every one is sent at once.
    for key in ["right", "right", "left", "left", "left"] {
        cx.simulate_keystrokes(key);
        cx.executor().advance_clock(Duration::from_millis(200));
        cx.run_until_parked();
    }
    assert_eq!(
        shell.video_commands_after_start(),
        [
            VideoCommand::Seek(10_000),
            VideoCommand::Seek(12_000), // the end
            VideoCommand::Seek(7_000),
            VideoCommand::Seek(2_000),
            VideoCommand::Seek(0), // the start
        ]
    );
    assert_eq!(view.update(cx, |v, _| video_position(v)), Some(0));
    assert_eq!(
        view.update(cx, |v, _| selected_name(v)),
        Some(String::from("clip.mp4")),
        "the list did not move"
    );
    assert!(view.update(cx, |v, _| v.quick_look));
}

/// A burst of arrows is one picture stream: the first is sent, the rest only move the time, and
/// the last target goes out through the trailing send. Holding a key is this burst repeated.
#[gpui::test]
fn rapid_arrow_seeks_coalesce_into_the_last_target(cx: &mut TestAppContext) {
    let _prefs = VIDEO_PREFS.lock();
    crate::prefs::set_video_rate(1.0);
    let (view, cx, shell) = playing_with_typeahead_decoys(cx);
    shell.send_video(VideoEvent::Ready(meta(12_000)));
    wait_until(cx, &view, "playing", |v| {
        video_state(v) == Some(VideoUiState::Playing)
    });
    shell.send_video(VideoEvent::State {
        playing: true,
        ended: false,
        position_ms: 5_000,
    });
    wait_until(cx, &view, "where it is", |v| {
        video_position(v) == Some(5_000)
    });
    shell.clear_video_commands();

    // One tap goes out at once; the four that follow it in the same burst only move the bar.
    cx.simulate_keystrokes("right");
    for _ in 0..4 {
        cx.simulate_keystrokes("left");
    }
    cx.run_until_parked();
    assert_eq!(
        shell.video_commands_after_start(),
        [VideoCommand::Seek(10_000)],
        "only the first target of the burst reached the player"
    );
    assert_eq!(
        view.update(cx, |v, _| video_position(v)),
        Some(0),
        "the bar followed every step"
    );
    assert_eq!(
        view.update(cx, |v, _| v.video_key_seek_pending.get()),
        Some(0),
        "the last step waits for the trailing send"
    );

    // The key stream stopped: the last target goes out once, not once per tap.
    cx.executor().advance_clock(Duration::from_millis(250));
    cx.run_until_parked();
    assert_eq!(
        shell.video_commands_after_start(),
        [VideoCommand::Seek(10_000), VideoCommand::Seek(0)],
        "the trailing send lands the last step"
    );
    assert!(
        view.update(cx, |v, _| v.video_key_seek_pending.get())
            .is_none(),
        "nothing is left to send"
    );
}

/// A seek in flight owns the bar's time: the player's reports still carry the spot it was at
/// before the seek. A picture at the asked spot ends the wait.
#[gpui::test]
fn the_bar_keeps_the_asked_spot_until_its_picture_lands(cx: &mut TestAppContext) {
    let _prefs = VIDEO_PREFS.lock();
    crate::prefs::set_video_rate(1.0);
    let (view, cx, shell) = playing_with_typeahead_decoys(cx);
    shell.send_video(VideoEvent::Ready(meta(12_000)));
    wait_until(cx, &view, "playing", |v| {
        video_state(v) == Some(VideoUiState::Playing)
    });
    shell.send_video(VideoEvent::State {
        playing: true,
        ended: false,
        position_ms: 5_000,
    });
    wait_until(cx, &view, "where it is", |v| {
        video_position(v) == Some(5_000)
    });

    cx.simulate_keystrokes("left");
    cx.run_until_parked();
    assert_eq!(
        shell.video_commands_after_start(),
        [VideoCommand::Seek(0)],
        "the first press is sent at once"
    );
    assert_eq!(view.update(cx, |v, _| video_position(v)), Some(0));

    // The player's next report is still the pre-seek spot: it must not pull the bar back.
    shell.send_video(VideoEvent::State {
        playing: true,
        ended: false,
        position_ms: 5_000,
    });
    cx.run_until_parked();
    assert_eq!(
        view.update(cx, |v, _| video_position(v)),
        Some(0),
        "the sampled old spot did not move the bar"
    );

    // A picture from before the seek replace the pixels, but not the time.
    shell.send_video(VideoEvent::Frame {
        image: crate::media::bgra_to_render_image(4, 2, vec![0x40; 32]).expect("a frame"),
        position_ms: 5_000,
    });
    cx.run_until_parked();
    assert_eq!(
        view.update(cx, |v, _| video_position(v)),
        Some(0),
        "an old picture replaces the pixels, not the time"
    );

    // The picture at the asked spot ends the wait.
    shell.send_video(VideoEvent::Frame {
        image: crate::media::bgra_to_render_image(4, 2, vec![0x40; 32]).expect("a frame"),
        position_ms: 0,
    });
    cx.run_until_parked();
    assert_eq!(view.update(cx, |v, _| video_position(v)), Some(0));
    assert!(
        view.update(cx, |v, _| v.video_seek_ask.get()).is_none(),
        "the ask is over"
    );
}

/// The footer's hints play, pause and seek: each click does what its key does, and the list stays
/// where it is.
#[gpui::test]
fn footer_hints_play_and_seek(cx: &mut TestAppContext) {
    let (view, cx, shell) = playing_with_typeahead_decoys(cx);
    shell.send_video(VideoEvent::Ready(meta(12_000)));
    wait_until(cx, &view, "playing", |v| {
        video_state(v) == Some(VideoUiState::Playing)
    });
    shell.send_video(VideoEvent::State {
        playing: true,
        ended: false,
        position_ms: 5_000,
    });
    wait_until(cx, &view, "where it is", |v| {
        video_position(v) == Some(5_000)
    });

    let click = |cx: &mut VisualTestContext, id: &'static str| {
        cx.run_until_parked();
        let bounds = cx
            .debug_bounds(id)
            .unwrap_or_else(|| panic!("{id} should be drawn"));
        cx.simulate_click(bounds.center(), Modifiers::none());
        cx.run_until_parked();
    };
    click(cx, "ql-hint-play");
    assert_eq!(
        view.update(cx, |v, _| video_state(v)),
        Some(VideoUiState::Paused),
        "the play hint pauses"
    );
    click(cx, "ql-hint-play");
    assert_eq!(
        view.update(cx, |v, _| video_state(v)),
        Some(VideoUiState::Playing)
    );

    click(cx, "ql-hint-seek-forward");
    assert_eq!(view.update(cx, |v, _| video_position(v)), Some(10_000));
    click(cx, "ql-hint-seek-back");
    assert_eq!(view.update(cx, |v, _| video_position(v)), Some(5_000));

    assert_eq!(
        view.update(cx, |v, _| selected_name(v)),
        Some(String::from("clip.mp4")),
        "a hint click doesn't move the list"
    );
    assert!(view.update(cx, |v, _| v.quick_look));
}

/// Space and Esc close Quick Look and stop the player at once; nothing more is asked of it, and a
/// video opened again gets a new one.
#[gpui::test]
fn closing_quick_look_stops_the_player_at_once(cx: &mut TestAppContext) {
    let (view, cx, shell) = playing("clip.mp4", cx);
    let asked = shell.video_commands().len();
    cx.simulate_keystrokes("space");
    assert!(!view.update(cx, |v, _| v.quick_look));
    assert_eq!(shell.stopped_videos(), 1, "closing stops the player");
    assert!(view.update(cx, |v, _| v.video_session.is_none()));
    // Nothing more is asked of the stopped player.
    cx.run_until_parked();
    assert_eq!(shell.video_commands().len(), asked);

    // Esc stops the player opened again the same way.
    cx.simulate_keystrokes("space");
    wait_until(
        cx,
        &view,
        "the player again",
        Explorer::video_player_ready_for_test,
    );
    assert_eq!(shell.video_opens.lock().len(), 2);
    cx.simulate_keystrokes("escape");
    assert!(!view.update(cx, |v, _| v.quick_look));
    assert_eq!(shell.stopped_videos(), 2);
}

/// The user switches to another window: Arke's was in front, and now isn't.
fn switch_away(cx: &mut VisualTestContext) {
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    cx.deactivate_window();
}

/// The user comes back to Arke.
fn switch_back(cx: &mut VisualTestContext) {
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
}

/// Switching to another window leaves Quick Look open while its video plays or starts, and the
/// player is left alone. Back in Arke it is still there, and closes as usual.
#[gpui::test]
fn switching_to_another_window_keeps_a_playing_video_open(cx: &mut TestAppContext) {
    let (view, cx, shell) = playing("clip.mp4", cx);

    // The player is still opening the file: Quick Look stays too, or its first moments would
    // depend on how fast the host is.
    switch_away(cx);
    assert!(
        view.update(cx, |v, _| v.quick_look),
        "Quick Look on a video that is starting stays open"
    );
    assert_eq!(shell.stopped_videos(), 0, "the player is left alone");

    switch_back(cx);
    shell.send_video(VideoEvent::Ready(meta(90_000)));
    wait_until(cx, &view, "playing", |v| {
        video_state(v) == Some(VideoUiState::Playing)
    });
    switch_away(cx);
    assert!(
        view.update(cx, |v, _| v.quick_look),
        "Quick Look on a video that is playing stays open"
    );
    assert_eq!(shell.stopped_videos(), 0, "the player is left alone");
    let asked = shell.video_commands_after_start();
    assert!(asked.is_empty(), "the player isn't paused: {asked:?}");

    // Windows' frame of the file isn't in yet, and the player is starting behind it: Quick Look
    // stays from the moment Space opened it.
    switch_back(cx);
    view.update(cx, |v, cx| {
        v.show_loading_for_test(
            PathBuf::from(r"C:\clips\clip.mp4"),
            file("clip.mp4", 4096),
            Instant::now(),
            cx,
        );
    });
    cx.run_until_parked();
    assert!(
        view.update(cx, |v, _| {
            matches!(
                v.preview.as_ref().map(|p| &p.body),
                Some(PreviewBody::Loading(_))
            ) && v.video_session.is_some()
        }),
        "the video waits for its frame with its player running"
    );
    switch_away(cx);
    assert!(
        view.update(cx, |v, _| v.quick_look),
        "Quick Look on a video waiting for its frame stays open"
    );
    assert_eq!(shell.stopped_videos(), 0, "the player is left alone");

    // Back in Arke it is still there; Space closes it as usual.
    switch_back(cx);
    assert!(view.update(cx, |v, _| v.quick_look));
    cx.simulate_keystrokes("space");
    assert!(!view.update(cx, |v, _| v.quick_look));
    assert_eq!(shell.stopped_videos(), 1, "closing stops the player");
}

/// A video that isn't playing (paused, or at its end): switching to another window closes its
/// Quick Look and stops the player, like any other Quick Look.
#[gpui::test]
fn switching_to_another_window_closes_a_video_that_is_not_playing(cx: &mut TestAppContext) {
    let (view, cx, shell) = playing("clip.mp4", cx);
    // This test is about a Quick Look that closes on blur; the settings default keeps it open.
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx).update(cx, |store, cx| {
            store.update(|st| st.keep_quick_look_on_blur = false, cx);
        });
    });
    cx.run_until_parked();

    // Paused.
    shell.send_video(VideoEvent::State {
        playing: false,
        ended: false,
        position_ms: 4_000,
    });
    wait_until(cx, &view, "paused", |v| {
        video_state(v) == Some(VideoUiState::Paused)
    });
    switch_away(cx);
    assert!(
        !view.update(cx, |v, _| v.quick_look),
        "Quick Look on a paused video closes"
    );
    assert_eq!(shell.stopped_videos(), 1, "its player is stopped");

    // At its end.
    switch_back(cx);
    cx.simulate_keystrokes("space");
    wait_until(
        cx,
        &view,
        "the player again",
        Explorer::video_player_ready_for_test,
    );
    shell.send_video(VideoEvent::State {
        playing: false,
        ended: true,
        position_ms: 90_000,
    });
    wait_until(cx, &view, "ended", |v| {
        video_state(v) == Some(VideoUiState::Ended)
    });
    switch_away(cx);
    assert!(
        !view.update(cx, |v, _| v.quick_look),
        "Quick Look on a video that ended closes"
    );
    assert_eq!(shell.stopped_videos(), 2, "its player is stopped");
}

/// Moving to the next item stops the video that was playing and starts the next one; Quick Look
/// stays open.
#[gpui::test]
fn switching_items_stops_the_played_video(cx: &mut TestAppContext) {
    let (view, cx, shell) = folder(vec![file("a.mp4", 4096), file("b.mp4", 4096)], cx);
    cx.simulate_keystrokes("down space");
    wait_until(
        cx,
        &view,
        "the first player",
        Explorer::video_player_ready_for_test,
    );
    assert_eq!(
        shell.video_opens.lock()[0].0,
        PathBuf::from(r"C:\clips\a.mp4")
    );

    // A drag left hanging when the item changed doesn't freeze the next video's time.
    view.update(cx, |v, _| v.video_seek_drag.set(true));
    cx.simulate_keystrokes("down");
    wait_until(cx, &view, "the next player", |_| {
        shell.video_opens.lock().len() == 2
    });
    wait_until(
        cx,
        &view,
        "the next player runs",
        Explorer::video_player_ready_for_test,
    );
    assert_eq!(shell.stopped_videos(), 1, "the video left is stopped");
    assert_eq!(
        shell.video_opens.lock()[1].0,
        PathBuf::from(r"C:\clips\b.mp4")
    );
    assert!(
        view.update(cx, |v, _| v.quick_look),
        "Quick Look stays open"
    );
    shell.send_video(VideoEvent::State {
        playing: true,
        ended: false,
        position_ms: 7_000,
    });
    wait_until(cx, &view, "the next video's time", |v| {
        video_position(v) == Some(7_000)
    });
}

/// A player that stops with an error: the still frame stays under the notice that the format can't
/// be played here, the controls go, and the session is let go.
#[gpui::test]
fn a_video_that_stops_playing_shows_the_notice(cx: &mut TestAppContext) {
    let (view, cx, shell) = playing("clip.mp4", cx);
    wait_until(cx, &view, "Windows' frame", |v| {
        video_frames(v).is_some_and(|frames| frames.poster.is_some())
    });
    shell.send_video(VideoEvent::Ready(meta(90_000)));
    wait_until(cx, &view, "playing", |v| {
        video_state(v) == Some(VideoUiState::Playing)
    });

    shell.send_video(VideoEvent::Error(String::from("no decoder")));
    wait_until(cx, &view, "the notice", |v| {
        video_state(v) == Some(VideoUiState::Unsupported)
    });
    assert_eq!(shell.stopped_videos(), 1);
    assert!(view.update(cx, |v, _| v.video_session.is_none()));
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("ql-video-unsupported").is_some(),
        "the unsupported notice is shown"
    );
    assert!(
        cx.debug_bounds("ql-video-seek").is_none(),
        "no controls to seek with"
    );
    // P has nothing to drive now.
    let asked = shell.video_commands().len();
    cx.simulate_keystrokes("p");
    cx.run_until_parked();
    assert_eq!(shell.video_commands().len(), asked);
}

/// A damaged video has no frame to fall back on, but it still says why: the video body and
/// placeholder stay under the unsupported notice, and the player is never started twice for it.
#[gpui::test]
fn a_damaged_video_shows_the_unsupported_notice(cx: &mut TestAppContext) {
    let (view, cx, shell) = playing("broken.mp4", cx);
    shell.send_video(VideoEvent::Error(String::from("damaged container")));
    wait_until(cx, &view, "the notice", |v| {
        video_state(v) == Some(VideoUiState::Unsupported)
    });
    assert_eq!(shell.stopped_videos(), 1);
    assert!(view.update(cx, |v, _| v.video_session.is_none()));
    assert!(
        view.read_with(cx, |v, _| {
            video_frames(v).is_some_and(|frames| frames.poster.is_none() && frames.live.is_none())
        }),
        "no picture: the video placeholder, not a generic empty state"
    );
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("ql-video-unsupported").is_some(),
        "the unsupported notice is shown"
    );
    assert_eq!(shell.video_opens.lock().len(), 1, "no second try");
}

/// A player that can't start at all (the host process won't run) still leaves a video body with
/// the unsupported notice, and is not asked again.
#[gpui::test]
fn a_player_that_cannot_start_is_not_retried(cx: &mut TestAppContext) {
    let (view, cx, shell) = folder(vec![file("unavailable.mp4", 4096)], cx);
    // The pane reads the preview first: a player asked for before the item is known would be
    // started again once its frame came, and that second try is not what this checks.
    view.update(cx, |v, cx| {
        v.preview_pane = true;
        cx.notify();
    });
    cx.simulate_keystrokes("down");
    wait_until(cx, &view, "the video", |v| video_state(v).is_some());
    cx.simulate_keystrokes("space");
    wait_until(cx, &view, "the notice", |v| {
        video_state(v) == Some(VideoUiState::Unsupported)
    });
    assert_eq!(shell.video_opens.lock().len(), 1, "asked once");
    assert!(
        view.update(cx, |v, _| v.video_session.is_none()),
        "no session left"
    );
    // Reopening Quick Look on the item that fell back to its icon starts nothing hidden.
    cx.simulate_keystrokes("space");
    cx.simulate_keystrokes("space");
    for _ in 0..10 {
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(shell.video_opens.lock().len(), 1, "never asked again");
}

/// A player that fails before any frame arrived keeps the video state (not a spinner and not the
/// generic empty state): the placeholder stays under the unsupported notice.
#[gpui::test]
fn a_failure_before_the_first_frame_keeps_the_video_state(cx: &mut TestAppContext) {
    let (view, cx, shell) = folder(vec![file("clip.mp4", 4096)], cx);
    cx.simulate_keystrokes("down space");
    // Wait only for the player to attach, not for a picture: the error must land before one.
    wait_until(cx, &view, "the player", |v| v.video_player_ready_for_test());
    shell.send_video(VideoEvent::Error(String::from("no decoder")));
    wait_until(cx, &view, "the notice", |v| {
        video_state(v) == Some(VideoUiState::Unsupported)
    });
    assert!(
        view.read_with(cx, |v, _| {
            video_frames(v).is_some_and(|frames| frames.live.is_none())
        }),
        "the video body is kept with its placeholder"
    );
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("ql-video-unsupported").is_some(),
        "the unsupported notice is shown"
    );
    assert!(view.update(cx, |v, _| v.video_session.is_none()));
}

/// Other files get no player at all, even with Quick Look open.
#[gpui::test]
fn a_file_that_is_not_a_video_starts_no_player(cx: &mut TestAppContext) {
    let (view, cx, shell) = folder(vec![file("notes.txt", 4096)], cx);
    cx.simulate_keystrokes("down space");
    wait_until(cx, &view, "the preview", previewed);
    cx.run_until_parked();
    assert!(
        shell.video_opens.lock().is_empty(),
        "{:?}",
        shell.video_opens.lock()
    );
    assert!(view.update(cx, |v, _| v.video_session.is_none()));
}

/// What the player reports about a portrait phone video.
fn portrait_meta(duration_ms: u64) -> VideoMeta {
    VideoMeta {
        duration_ms,
        width: 1080,
        height: 1920,
        has_audio: true,
        frame_ms: 33,
    }
}

/// Quick Look's card and stage on screen, once drawn.
fn look_bounds(cx: &mut VisualTestContext) -> (Bounds<Pixels>, Bounds<Pixels>) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let card = cx.debug_bounds("quick-look").expect("the card is drawn");
    let stage = cx.debug_bounds("ql-stage").expect("the stage is drawn");
    (card, stage)
}

/// The plain card's size and the least width a portrait card has, for the window on screen.
fn plain_card(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> (gpui::Size<Pixels>, Pixels) {
    view.update(cx, |v, _| v.look_card_for_test())
}

/// A portrait video gets a tall card once the player has reported its size: the stage's long side
/// went to the player as the frame box (the orientation isn't known when it starts), the card is
/// as tall as the plain one and narrower, and the controls sit in a strip under the picture, not
/// on it.
#[gpui::test]
fn a_portrait_video_gets_a_tall_card(cx: &mut TestAppContext) {
    let (view, cx, shell) = folder(vec![file("clip.mp4", 4096)], cx);
    cx.simulate_keystrokes("down space");
    wait_until(cx, &view, "the player", |v| {
        v.video_player_ready_for_test() && video_state(v).is_some()
    });
    let (_, options) = shell.video_opens.lock()[0].clone();
    assert_eq!(
        options.max_w, options.max_h,
        "the stage's long side on both axes: {options:?}"
    );
    assert!(options.max_w > 0);

    // Until the size is known the card is the plain one.
    let (before, _) = look_bounds(cx);
    assert!(
        before.size.width > before.size.height,
        "the plain card is wide: {:?}",
        before.size
    );

    shell.send_video(VideoEvent::Ready(portrait_meta(90_000)));
    wait_until(cx, &view, "playing", |v| {
        video_state(v) == Some(VideoUiState::Playing)
    });
    let (card, stage) = look_bounds(cx);
    let (plain, hints_min_w) = plain_card(&view, cx);
    assert_eq!(card.size.height, plain.height, "as tall as the plain card");
    assert!(
        card.size.width < plain.width,
        "narrower than the plain card: {:?} in {:?}",
        card.size,
        plain
    );
    assert!(
        card.size.width >= hints_min_w,
        "wide enough for the controls and key hints: {:?}",
        card.size.width
    );
    assert_eq!(
        stage.size.width, card.size.width,
        "the stage is the card's width"
    );

    // The picture has the stage above the control bar's strip.
    let picture = cx
        .debug_bounds("ql-video-picture")
        .expect("the picture's box");
    let bar = cx.debug_bounds("ql-video-bar").expect("the bar's strip");
    assert_eq!(picture.origin.x, stage.origin.x);
    assert_eq!(
        picture.size.width, stage.size.width,
        "the picture's box is the stage's width"
    );
    assert!(
        bar.origin.y >= picture.origin.y + picture.size.height,
        "the strip is under the picture: bar {:?}, picture {:?}",
        bar,
        picture
    );
    // Within the stage's bottom hairline (`ql-stage`'s box includes its border).
    assert!(
        (bar.origin.y + bar.size.height - (stage.origin.y + stage.size.height)).abs() <= px(1.),
        "the strip ends with the stage: bar bottom {:?}, stage bottom {:?}",
        bar.origin.y + bar.size.height,
        stage.origin.y + stage.size.height
    );
    assert!(
        bar.size.height < crate::theme::scaled_px(80.),
        "a strip, not a share of the stage: {:?}",
        bar.size.height
    );
    let controls = cx.debug_bounds("ql-video-controls").expect("the controls");
    assert!(
        controls.origin.y >= bar.origin.y
            && controls.origin.y + controls.size.height <= bar.origin.y + bar.size.height + px(1.),
        "the controls are in the strip: {controls:?} in {bar:?}"
    );
}

/// A landscape video gets a card that hugs the picture: the stage keeps the picture's 16:9, the
/// plain card's extra width is gone, and the controls still float over the stage's bottom.
#[gpui::test]
fn a_landscape_video_gets_a_card_that_follows_the_picture(cx: &mut TestAppContext) {
    let (view, cx, shell) = folder(vec![file("clip.mp4", 4096)], cx);
    cx.simulate_keystrokes("down space");
    wait_until(cx, &view, "the player", |v| {
        v.video_player_ready_for_test() && video_state(v).is_some()
    });
    shell.send_video(VideoEvent::Ready(meta(90_000)));
    wait_until(cx, &view, "playing", |v| {
        video_state(v) == Some(VideoUiState::Playing)
    });
    let (card, stage) = look_bounds(cx);
    let (plain, _) = plain_card(&view, cx);
    assert_eq!(
        card.size.width, plain.width,
        "the 3:2 window runs out of width before 16:9 does"
    );
    assert!(
        card.size.height < plain.height,
        "the stage's extra height is gone: {:?} in {:?}",
        card.size,
        plain
    );
    assert!(card.size.width > card.size.height, "wide: {:?}", card.size);
    let ratio = stage.size.width / stage.size.height;
    assert!(
        (ratio - 16. / 9.).abs() < 0.01,
        "the stage keeps the picture's ratio: {stage:?}"
    );
    assert!(
        cx.debug_bounds("ql-video-bar").is_none(),
        "no strip: the controls float"
    );
    assert!(
        cx.debug_bounds("ql-video-controls").is_some(),
        "the controls are there"
    );
    assert!(
        cx.debug_bounds("ql-video-picture").is_none(),
        "no picture's box either"
    );
}

/// Stepping down the list, the card follows each item: tall for a portrait video, fitted to the
/// picture again for a landscape one, and the plain card for a picture.
#[gpui::test]
fn stepping_between_portrait_and_landscape_resizes_the_card(cx: &mut TestAppContext) {
    let (view, cx, shell) = folder(
        vec![
            file("a.mp4", 4096),
            file("b.mp4", 4096),
            file("c.png", 4096),
        ],
        cx,
    );
    let (plain, _) = plain_card(&view, cx);

    cx.simulate_keystrokes("down space");
    wait_until(
        cx,
        &view,
        "the first player",
        Explorer::video_player_ready_for_test,
    );
    shell.send_video(VideoEvent::Ready(portrait_meta(90_000)));
    wait_until(cx, &view, "the first video's size", |v| {
        video_meta(v).is_some_and(|m| m.height > m.width)
    });
    let (card, _) = look_bounds(cx);
    assert!(card.size.height > card.size.width, "tall: {:?}", card.size);
    assert_eq!(card.size.height, plain.height);

    cx.simulate_keystrokes("down");
    wait_until(cx, &view, "the next player", |_| {
        shell.video_opens.lock().len() == 2
    });
    wait_until(cx, &view, "the next player runs", |v| {
        v.video_player_ready_for_test() && video_state(v).is_some()
    });
    // Until the size is reported, the card is back to the plain one: nothing is left over.
    let (card, _) = look_bounds(cx);
    assert_eq!(card.size, plain, "plain until the size is known");
    shell.send_video(VideoEvent::Ready(meta(90_000)));
    wait_until(cx, &view, "the next video's size", |v| {
        video_meta(v).is_some_and(|m| m.width > m.height)
    });
    let (card, stage) = look_bounds(cx);
    assert_eq!(
        card.size.width, plain.width,
        "the stage runs out of width before 16:9 does"
    );
    assert!(
        card.size.height < plain.height,
        "fitted to the picture, not the plain card: {:?} in {:?}",
        card.size,
        plain
    );
    assert!(
        (stage.size.width / stage.size.height - 16. / 9.).abs() < 0.01,
        "the stage keeps the picture's ratio: {stage:?}"
    );

    cx.simulate_keystrokes("down");
    wait_until(cx, &view, "the picture previewed", |v| {
        v.preview
            .as_ref()
            .is_some_and(|p| p.entry.name.as_ref() == "c.png" && previewed(v))
    });
    let (card, _) = look_bounds(cx);
    assert_eq!(card.size, plain, "wide for a picture");
    assert!(cx.debug_bounds("ql-video").is_none(), "no video on screen");
}

// ───────────────────────── Resuming where it stopped ─────────────────────────

/// Where Quick Look would start `path`, as the positions store sees it now.
fn resume_at(path: &std::path::Path, cx: &mut VisualTestContext) -> Option<u64> {
    cx.update(|_, cx| crate::video_positions::VideoPositions::resume_at(path, cx))
}

/// Quick Look open on the folder's only video, with `Ready` reported for it (90 s long) and the
/// player playing from `position_ms`.
fn opened_at(
    position_ms: u64,
    cx: &mut TestAppContext,
) -> (Entity<Explorer>, &mut VisualTestContext, Arc<FakeShell>) {
    let (view, cx, shell) = folder(vec![file("clip.mp4", 4096)], cx);
    cx.simulate_keystrokes("down space");
    wait_until(
        cx,
        &view,
        "the player",
        Explorer::video_player_ready_for_test,
    );
    shell.send_video(VideoEvent::Ready(meta(90_000)));
    shell.send_video(VideoEvent::State {
        playing: true,
        ended: false,
        position_ms,
    });
    wait_until(cx, &view, "playing there", |v| {
        video_position(v) == Some(position_ms) && video_state(v) == Some(VideoUiState::Playing)
    });
    (view, cx, shell)
}

/// A video stopped partway is resumed there next time: the player is opened still, `Ready` is
/// answered with a `Seek` to that spot and a `Play`, and the bar shows it at once.
#[gpui::test]
fn a_video_resumes_where_it_stopped(cx: &mut TestAppContext) {
    let (view, cx, shell) = opened_at(60_000, cx);
    cx.simulate_keystrokes("escape");
    wait_until(cx, &view, "closed", |v| !v.quick_look);
    let path = PathBuf::from(r"C:\clips\clip.mp4");
    assert_eq!(
        resume_at(&path, cx),
        Some(60_000),
        "where it stopped is remembered"
    );

    cx.simulate_keystrokes("space");
    wait_until(cx, &view, "the second player", |_| {
        shell.video_opens.lock().len() == 2
    });
    assert!(
        !shell.video_opens.lock()[1].1.autoplay,
        "opened still the second time too"
    );
    shell.clear_video_commands();
    shell.send_video(VideoEvent::Ready(meta(90_000)));
    wait_until(cx, &view, "resumed", |v| video_position(v) == Some(60_000));
    assert_eq!(
        shell.video_commands(),
        [VideoCommand::Seek(60_000), VideoCommand::Play],
        "Ready is answered with a seek to the spot, then play"
    );
}

/// A video that was watched to the end starts over next time, and isn't remembered.
#[gpui::test]
fn a_finished_video_starts_over(cx: &mut TestAppContext) {
    let (view, cx, shell) = opened_at(88_000, cx);
    shell.send_video(VideoEvent::State {
        playing: false,
        ended: true,
        position_ms: 90_000,
    });
    wait_until(cx, &view, "ended", |v| {
        video_state(v) == Some(VideoUiState::Ended)
    });
    cx.simulate_keystrokes("escape");
    wait_until(cx, &view, "closed", |v| !v.quick_look);
    assert_eq!(
        resume_at(Path::new(r"C:\clips\clip.mp4"), cx),
        None,
        "finished isn't worth going back to"
    );

    cx.simulate_keystrokes("space");
    wait_until(cx, &view, "the second player", |_| {
        shell.video_opens.lock().len() == 2
    });
    shell.clear_video_commands();
    shell.send_video(VideoEvent::Ready(meta(90_000)));
    wait_until(cx, &view, "playing", |v| {
        video_state(v) == Some(VideoUiState::Playing)
    });
    assert_eq!(
        shell.video_commands(),
        [VideoCommand::Play],
        "from the start, no seek"
    );
}

/// A video only opened for a moment starts over too.
#[gpui::test]
fn a_barely_started_video_starts_over(cx: &mut TestAppContext) {
    let (view, cx, shell) = opened_at(2_000, cx);
    cx.simulate_keystrokes("escape");
    wait_until(cx, &view, "closed", |v| !v.quick_look);
    assert_eq!(resume_at(Path::new(r"C:\clips\clip.mp4"), cx), None);

    cx.simulate_keystrokes("space");
    wait_until(cx, &view, "the second player", |_| {
        shell.video_opens.lock().len() == 2
    });
    shell.clear_video_commands();
    shell.send_video(VideoEvent::Ready(meta(90_000)));
    wait_until(cx, &view, "playing", |v| {
        video_state(v) == Some(VideoUiState::Playing)
    });
    assert_eq!(shell.video_commands(), [VideoCommand::Play]);
}

/// Stepping to the next item stops the video, and that stop is remembered like a close.
#[gpui::test]
fn stepping_away_records_the_position(cx: &mut TestAppContext) {
    let (view, cx, shell) = folder(vec![file("a.mp4", 4096), file("b.mp4", 4096)], cx);
    cx.simulate_keystrokes("down space");
    wait_until(
        cx,
        &view,
        "the first player",
        Explorer::video_player_ready_for_test,
    );
    shell.send_video(VideoEvent::Ready(meta(90_000)));
    shell.send_video(VideoEvent::State {
        playing: true,
        ended: false,
        position_ms: 45_000,
    });
    wait_until(cx, &view, "at 45 s", |v| video_position(v) == Some(45_000));

    cx.simulate_keystrokes("down");
    wait_until(cx, &view, "the next player", |_| {
        shell.video_opens.lock().len() == 2
    });
    assert_eq!(
        resume_at(Path::new(r"C:\clips\a.mp4"), cx),
        Some(45_000),
        "stepping away is a stop"
    );
    assert_eq!(resume_at(Path::new(r"C:\clips\b.mp4"), cx), None);
}

/// A remembered spot past the end of a file that got shorter isn't resumed: the player starts
/// from the beginning rather than seeking outside it.
#[gpui::test]
fn a_spot_past_the_end_of_a_shorter_file_is_ignored(cx: &mut TestAppContext) {
    let (view, cx, shell) = opened_at(60_000, cx);
    cx.simulate_keystrokes("escape");
    wait_until(cx, &view, "closed", |v| !v.quick_look);

    // The same path, now a 50 s file.
    cx.simulate_keystrokes("space");
    wait_until(cx, &view, "the second player", |_| {
        shell.video_opens.lock().len() == 2
    });
    shell.clear_video_commands();
    shell.send_video(VideoEvent::Ready(VideoMeta {
        duration_ms: 50_000,
        ..meta(50_000)
    }));
    wait_until(cx, &view, "playing", |v| {
        video_state(v) == Some(VideoUiState::Playing)
    });
    assert_eq!(
        shell.video_commands(),
        [VideoCommand::Play],
        "the remembered spot is inside what the file used to be, not what it is"
    );
}

/// Reopens the video that was closed at `position_ms` and reports `Ready` for it: the second
/// open, with the remembered spot on screen.
fn reopened_at(
    view: &Entity<Explorer>,
    cx: &mut VisualTestContext,
    shell: &FakeShell,
    position_ms: u64,
) {
    cx.simulate_keystrokes("space");
    wait_until(cx, view, "the second player", |_| {
        shell.video_opens.lock().len() == 2
    });
    shell.clear_video_commands();
    shell.send_video(VideoEvent::Ready(meta(90_000)));
    wait_until(cx, view, "resumed", |v| {
        video_position(v) == Some(position_ms)
    });
}

/// A video that opens at a remembered spot says so, and its "Start over" goes back to 0:00.
#[gpui::test]
fn a_resumed_video_says_so_and_can_start_over(cx: &mut TestAppContext) {
    let (view, cx, shell) = opened_at(60_000, cx);
    cx.simulate_keystrokes("escape");
    wait_until(cx, &view, "closed", |v| !v.quick_look);
    reopened_at(&view, cx, &shell, 60_000);

    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let pill = cx
        .debug_bounds("ql-video-resume")
        .expect("the resume pill over the picture");
    let button = cx
        .debug_bounds("ql-video-start-over")
        .expect("the pill's Start over");
    assert!(
        button.top() >= pill.top() && button.bottom() <= pill.bottom(),
        "{button:?} inside {pill:?}"
    );

    shell.clear_video_commands();
    cx.simulate_click(button.center(), Modifiers::none());
    cx.run_until_parked();
    assert_eq!(
        view.read_with(cx, |v, _| video_position(v)),
        Some(0),
        "back to the start"
    );
    assert_eq!(
        shell.video_commands(),
        [VideoCommand::Seek(0)],
        "one seek to 0:00; it was already playing"
    );
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("ql-video-resume").is_none(),
        "the pill said its part"
    );
}

/// The pill goes as soon as playback moves (a key here), and on its own after a while.
#[gpui::test]
fn the_resume_pill_goes_when_playback_moves(cx: &mut TestAppContext) {
    let (view, cx, shell) = opened_at(60_000, cx);
    cx.simulate_keystrokes("escape");
    wait_until(cx, &view, "closed", |v| !v.quick_look);
    reopened_at(&view, cx, &shell, 60_000);
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(cx.debug_bounds("ql-video-resume").is_some());

    cx.simulate_keystrokes("p");
    cx.run_until_parked();
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("ql-video-resume").is_none(),
        "paused: the pill is gone"
    );

    cx.simulate_keystrokes("k");
    cx.run_until_parked();
    assert_eq!(
        view.read_with(cx, |v, _| video_state(v)),
        Some(VideoUiState::Playing)
    );

    // A click on the picture goes too.
    pointer_onto_card(cx);
    cx.simulate_keystrokes("escape");
    wait_until(cx, &view, "closed", |v| !v.quick_look);
    cx.simulate_keystrokes("space");
    wait_until(cx, &view, "the third player", |_| {
        shell.video_opens.lock().len() == 3
    });
    shell.send_video(VideoEvent::Ready(meta(90_000)));
    wait_until(cx, &view, "resumed again", |v| {
        video_position(v) == Some(60_000)
    });
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(cx.debug_bounds("ql-video-resume").is_some());
    let stage = cx.debug_bounds("ql-stage").expect("the stage");
    cx.simulate_click(stage.center(), Modifiers::none());
    cx.run_until_parked();
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("ql-video-resume").is_none(),
        "a click moved playback on: gone"
    );
}

/// The pill times out after 8 s on screen.
#[gpui::test]
fn the_resume_pill_times_out(cx: &mut TestAppContext) {
    let (view, cx, shell) = opened_at(60_000, cx);
    cx.simulate_keystrokes("escape");
    wait_until(cx, &view, "closed", |v| !v.quick_look);
    reopened_at(&view, cx, &shell, 60_000);
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(cx.debug_bounds("ql-video-resume").is_some());
    cx.executor()
        .advance_clock(Duration::from_millis(8_000) + Duration::from_millis(80));
    cx.run_until_parked();
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("ql-video-resume").is_none(),
        "past its time: gone"
    );
}

/// A video that starts at 0:00 has nothing to say about resuming.
#[gpui::test]
fn a_video_from_the_start_has_no_resume_pill(cx: &mut TestAppContext) {
    let (_view, cx, _shell) = controls_shown(cx);
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(cx.debug_bounds("ql-video-resume").is_none());
}

/// A same-media re-open for a bigger stage is the same viewing carrying on: no pill, even when
/// the first open had one.
#[gpui::test]
fn a_resize_reopen_drops_the_resume_pill(cx: &mut TestAppContext) {
    let (view, cx, shell) = opened_at(60_000, cx);
    cx.simulate_keystrokes("escape");
    wait_until(cx, &view, "closed", |v| !v.quick_look);
    reopened_at(&view, cx, &shell, 60_000);
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(cx.debug_bounds("ql-video-resume").is_some());

    cx.simulate_resize(gpui::size(px(1_400.), px(800.)));
    view.update(cx, |v, cx| v.refresh_video_frame_size_for_test(cx));
    wait_until(cx, &view, "the replacement player", |_| {
        shell.video_opens.lock().len() == 3
    });
    shell.clear_video_commands();
    shell.send_video(VideoEvent::Ready(meta(90_000)));
    wait_until(cx, &view, "resumed for the bigger stage", |v| {
        video_position(v) == Some(60_000) && video_state(v) == Some(VideoUiState::Playing)
    });
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("ql-video-resume").is_none(),
        "a re-open is not a new visit"
    );
}

// ───────────────────── Controls: fading and dragging ─────────────────────

/// Quick Look open on a landscape video, playing, with the controls drawn; the pointer is put
/// somewhere first so hover changes are registered from there.
fn controls_shown(
    cx: &mut TestAppContext,
) -> (Entity<Explorer>, &mut VisualTestContext, Arc<FakeShell>) {
    let (view, cx, shell) = playing("clip.mp4", cx);
    shell.send_video(VideoEvent::Ready(meta(90_000)));
    shell.send_video(VideoEvent::State {
        playing: true,
        ended: false,
        position_ms: 10_000,
    });
    wait_until(cx, &view, "playing", |v| {
        video_state(v) == Some(VideoUiState::Playing) && video_position(v) == Some(10_000)
    });
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    (view, cx, shell)
}

/// The pointer onto the card, over the picture's middle (not over the controls).
fn pointer_onto_card(cx: &mut VisualTestContext) {
    let stage = cx.debug_bounds("ql-stage").expect("the stage");
    let mid = point(
        stage.origin.x + stage.size.width / 2.,
        stage.origin.y + stage.size.height / 2.,
    );
    cx.simulate_mouse_move(mid, None, Modifiers::none());
    cx.run_until_parked();
}

/// The pointer off the card, into the list behind it.
fn pointer_off_card(cx: &mut VisualTestContext) {
    // A fixed point in the sidebar on the left (the card keeps a margin there): the stage may be
    // gone, as after Quick Look closed.
    cx.simulate_mouse_move(point(px(4.), px(4.)), None, Modifiers::none());
    cx.run_until_parked();
}

/// Past the linger and the fade.
fn after_linger(cx: &mut VisualTestContext) {
    cx.executor().advance_clock(
        Duration::from_millis(1500) + crate::motion::FAST + Duration::from_millis(60),
    );
    cx.run_until_parked();
}

/// Past the idle countdown on the picture and the fade.
fn after_idle(cx: &mut VisualTestContext) {
    cx.executor().advance_clock(
        Duration::from_millis(2500) + crate::motion::FAST + Duration::from_millis(60),
    );
    cx.run_until_parked();
}

/// Let any debounced stage re-open finish, so a following click can't land while a replacement
/// player is starting.
fn settle_video_resize(cx: &mut VisualTestContext, view: &Entity<Explorer>) {
    for _ in 0..4 {
        // A timer that fired starts the replacement on a background thread; wait for its player
        // before deciding there is nothing left to settle.
        wait_until(cx, view, "the settled player", |v| {
            v.video_player_ready_for_test()
        });
        if !view.read_with(cx, |v, _| v.video_resize_pending_for_test()) {
            return;
        }
        cx.executor()
            .advance_clock(Duration::from_millis(320) + Duration::from_millis(40));
        cx.run_until_parked();
    }
    assert!(
        !view.read_with(cx, |v, _| v.video_resize_pending_for_test()),
        "the resize settled"
    );
}

fn controls_bounds(cx: &mut VisualTestContext) -> Option<Bounds<Pixels>> {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    cx.debug_bounds("ql-video-controls")
}

/// Playing, with the pointer away from the card for a moment, the controls fade and go: nothing
/// covers the subtitles. The pointer back on the card brings them at once.
#[gpui::test]
fn the_controls_fade_when_the_pointer_leaves(cx: &mut TestAppContext) {
    let (_view, cx, _shell) = controls_shown(cx);
    let before = controls_bounds(cx).expect("the controls are drawn");
    pointer_onto_card(cx);
    assert!(controls_bounds(cx).is_some(), "on the card: shown");
    pointer_off_card(cx);
    assert!(controls_bounds(cx).is_some(), "not at once: they linger");
    after_linger(cx);
    assert!(
        controls_bounds(cx).is_none(),
        "past the linger: gone, nothing over the picture"
    );
    pointer_onto_card(cx);
    let back = controls_bounds(cx).expect("back on the card: shown at once");
    assert_eq!(back, before, "where they were");
}

/// A pointer resting on the picture does not keep the bar over the subtitles forever: after the
/// idle countdown it fades, and any movement brings it back.
#[gpui::test]
fn controls_hide_while_the_pointer_rests_on_the_picture(cx: &mut TestAppContext) {
    let (_view, cx, _shell) = controls_shown(cx);
    pointer_onto_card(cx);
    assert!(controls_bounds(cx).is_some(), "on the picture: shown");
    after_idle(cx);
    assert!(
        controls_bounds(cx).is_none(),
        "still on the picture but idle: gone"
    );
    let stage = cx.debug_bounds("ql-stage").expect("the stage");
    let mid = point(
        stage.origin.x + stage.size.width / 2. + px(2.),
        stage.origin.y + stage.size.height / 2.,
    );
    cx.simulate_mouse_move(mid, None, Modifiers::none());
    cx.run_until_parked();
    assert!(
        controls_bounds(cx).is_some(),
        "a move brings them back at once"
    );
    after_idle(cx);
    assert!(
        controls_bounds(cx).is_none(),
        "another still window lets them go again"
    );
}

/// The bar itself is not idle space: the pointer on it keeps the controls through both timers.
#[gpui::test]
fn the_bar_keeps_the_controls_visible(cx: &mut TestAppContext) {
    let (_view, cx, _shell) = controls_shown(cx);
    pointer_onto_card(cx);
    let bar = cx
        .debug_bounds("ql-video-controls")
        .expect("the controls are drawn");
    let on = point(
        bar.origin.x + bar.size.width / 2.,
        bar.origin.y + bar.size.height / 2.,
    );
    cx.simulate_mouse_move(on, None, Modifiers::none());
    cx.run_until_parked();
    cx.executor().advance_clock(
        Duration::from_millis(2500)
            + Duration::from_millis(1500)
            + crate::motion::FAST
            + Duration::from_millis(100),
    );
    cx.run_until_parked();
    assert!(
        controls_bounds(cx).is_some(),
        "the pointer is on the bar: it stays"
    );
    let stage = cx.debug_bounds("ql-stage").expect("the stage");
    let mid = point(
        stage.origin.x + stage.size.width / 2.,
        stage.origin.y + stage.size.height / 2.,
    );
    cx.simulate_mouse_move(mid, None, Modifiers::none());
    after_idle(cx);
    assert!(
        controls_bounds(cx).is_none(),
        "back on the picture and idle: gone"
    );
}

/// A pause keeps the controls: whoever paused likely wants them, even with the pointer still.
#[gpui::test]
fn a_paused_video_keeps_the_controls_when_idle(cx: &mut TestAppContext) {
    let (view, cx, shell) = controls_shown(cx);
    shell.send_video(VideoEvent::State {
        playing: false,
        ended: false,
        position_ms: 10_000,
    });
    wait_until(cx, &view, "paused", |v| {
        video_state(v) == Some(VideoUiState::Paused)
    });
    pointer_onto_card(cx);
    after_idle(cx);
    assert!(controls_bounds(cx).is_some(), "paused: they stay");
}

fn cursor_visible(cx: &mut VisualTestContext) -> bool {
    cx.update(|_, cx| cx.is_cursor_visible())
}

/// A playing video whose pointer rests on the picture hides the pointer with the controls; a
/// move brings both back at once.
#[gpui::test]
fn the_cursor_hides_while_the_pointer_rests_on_the_picture(cx: &mut TestAppContext) {
    let (_view, cx, _shell) = controls_shown(cx);
    pointer_onto_card(cx);
    assert!(
        cursor_visible(cx),
        "moving over the picture shows the pointer"
    );
    cx.executor().advance_clock(Duration::from_millis(2_000));
    cx.run_until_parked();
    assert!(
        cursor_visible(cx),
        "nothing hides before the idle countdown runs out"
    );
    after_idle(cx);
    assert!(
        !cursor_visible(cx),
        "idle on a playing picture hides the pointer"
    );
    let stage = cx.debug_bounds("ql-stage").expect("the stage");
    let mid = point(
        stage.origin.x + stage.size.width / 2. + px(2.),
        stage.origin.y + stage.size.height / 2.,
    );
    cx.simulate_mouse_move(mid, None, Modifiers::none());
    cx.run_until_parked();
    assert!(cursor_visible(cx), "a move brings the pointer back at once");
    assert!(controls_bounds(cx).is_some(), "and the controls with it");
    after_idle(cx);
    assert!(
        !cursor_visible(cx),
        "another still window hides the pointer again"
    );
}

/// Paused or ended, resting on the picture leaves the pointer alone.
#[gpui::test]
fn a_paused_video_does_not_hide_the_cursor_when_idle(cx: &mut TestAppContext) {
    let (view, cx, shell) = controls_shown(cx);
    shell.send_video(VideoEvent::State {
        playing: false,
        ended: false,
        position_ms: 10_000,
    });
    wait_until(cx, &view, "paused", |v| {
        video_state(v) == Some(VideoUiState::Paused)
    });
    pointer_onto_card(cx);
    after_idle(cx);
    assert!(
        cursor_visible(cx),
        "a paused video must not hide the pointer"
    );
}

/// When playback pauses on its own, a pointer hidden by the video comes back.
#[gpui::test]
fn pausing_the_video_shows_a_hidden_cursor(cx: &mut TestAppContext) {
    let (view, cx, shell) = controls_shown(cx);
    pointer_onto_card(cx);
    after_idle(cx);
    assert!(!cursor_visible(cx), "hidden while playing");
    shell.send_video(VideoEvent::State {
        playing: false,
        ended: false,
        position_ms: 10_000,
    });
    wait_until(cx, &view, "paused", |v| {
        video_state(v) == Some(VideoUiState::Paused)
    });
    cx.run_until_parked();
    assert!(cursor_visible(cx), "pausing shows the pointer again");
}

/// The bar is for operating the video: the pointer on it stays visible through both timers.
#[gpui::test]
fn the_bar_keeps_the_cursor_visible(cx: &mut TestAppContext) {
    let (_view, cx, _shell) = controls_shown(cx);
    pointer_onto_card(cx);
    let bar = cx
        .debug_bounds("ql-video-controls")
        .expect("the controls are drawn");
    let on = point(
        bar.origin.x + bar.size.width / 2.,
        bar.origin.y + bar.size.height / 2.,
    );
    cx.simulate_mouse_move(on, None, Modifiers::none());
    cx.run_until_parked();
    cx.executor().advance_clock(
        Duration::from_millis(2500)
            + Duration::from_millis(1500)
            + crate::motion::FAST
            + Duration::from_millis(100),
    );
    cx.run_until_parked();
    assert!(
        controls_bounds(cx).is_some(),
        "the pointer is on the bar: the controls stay"
    );
    assert!(
        cursor_visible(cx),
        "and the pointer stays visible with them"
    );
}

/// Leaving the video into the list, or closing Quick Look without moving the mouse, shows a
/// hidden pointer again and leaves no timer to hide it later.
#[gpui::test]
fn leaving_the_video_or_closing_quick_look_shows_the_cursor(cx: &mut TestAppContext) {
    let (view, cx, _shell) = controls_shown(cx);
    pointer_onto_card(cx);
    after_idle(cx);
    assert!(!cursor_visible(cx), "hidden while resting on the picture");
    pointer_off_card(cx);
    assert!(
        cursor_visible(cx),
        "leaving the video area shows the pointer"
    );

    pointer_onto_card(cx);
    after_idle(cx);
    assert!(!cursor_visible(cx), "hidden again on the picture");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(
        !view.read_with(cx, |v, _| v.quick_look),
        "Esc closed Quick Look"
    );
    assert!(
        cursor_visible(cx),
        "closing Quick Look shows the pointer again"
    );
    after_idle(cx);
    after_linger(cx);
    assert!(
        cursor_visible(cx),
        "no leftover countdown hides it over the list"
    );
}

/// A portrait card's strip never fades, but a playing video there still hides the pointer when it
/// rests on the picture; the strip itself keeps the pointer visible.
#[gpui::test]
fn a_portrait_video_hides_the_cursor_on_the_picture_only(cx: &mut TestAppContext) {
    let (view, cx, shell) = playing("tall.mp4", cx);
    shell.send_video(VideoEvent::Ready(portrait_meta(90_000)));
    shell.send_video(VideoEvent::State {
        playing: true,
        ended: false,
        position_ms: 1_000,
    });
    wait_until(cx, &view, "playing a portrait video", |v| {
        video_state(v) == Some(VideoUiState::Playing)
    });
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let picture = cx
        .debug_bounds("ql-video-picture")
        .expect("the picture's box");
    cx.simulate_mouse_move(picture.center(), None, Modifiers::none());
    cx.run_until_parked();
    after_idle(cx);
    assert!(
        cx.debug_bounds("ql-video-bar").is_some(),
        "the strip stays drawn"
    );
    assert!(
        !cursor_visible(cx),
        "resting on the playing portrait picture hides the pointer"
    );
    let picture = cx
        .debug_bounds("ql-video-picture")
        .expect("the picture's box");
    cx.simulate_mouse_move(
        point(picture.center().x + px(2.), picture.center().y),
        None,
        Modifiers::none(),
    );
    cx.run_until_parked();
    assert!(cursor_visible(cx), "a move brings the pointer back");
    let bar = cx.debug_bounds("ql-video-bar").expect("the bar's strip");
    cx.simulate_mouse_move(bar.center(), None, Modifiers::none());
    cx.run_until_parked();
    cx.executor().advance_clock(
        Duration::from_millis(2500)
            + Duration::from_millis(1500)
            + crate::motion::FAST
            + Duration::from_millis(100),
    );
    cx.run_until_parked();
    assert!(cursor_visible(cx), "the pointer on the strip stays visible");
}

/// Leaving theater mode shows a pointer the video hid, without waiting for a mouse move.
#[gpui::test]
fn leaving_theater_shows_a_hidden_cursor(cx: &mut TestAppContext) {
    let (view, cx, _shell) = controls_shown(cx);
    pointer_onto_card(cx);
    after_idle(cx);
    assert!(!cursor_visible(cx), "hidden on the plain picture");
    cx.simulate_keystrokes("t");
    assert_eq!(look_mode(&view, cx), LookMode::Theater);
    assert!(
        cursor_visible(cx),
        "switching modes shows the pointer again"
    );
    settle_video_resize(cx, &view);
    let stage = cx.debug_bounds("ql-stage").expect("the theater stage");
    let mid = point(
        stage.origin.x + stage.size.width / 2. + px(2.),
        stage.origin.y + stage.size.height / 2.,
    );
    cx.simulate_mouse_move(mid, None, Modifiers::none());
    cx.run_until_parked();
    after_idle(cx);
    assert!(!cursor_visible(cx), "hidden again on the theater picture");
    cx.simulate_keystrokes("escape");
    assert_eq!(look_mode(&view, cx), LookMode::Normal);
    assert!(
        cursor_visible(cx),
        "leaving theater shows the pointer again"
    );
}

/// A non-video preview keeps the pointer: only a playing video hides it on idle.
#[gpui::test]
fn a_text_preview_never_hides_the_cursor(cx: &mut TestAppContext) {
    let (view, cx, _shell) = folder(vec![file("notes.txt", 16)], cx);
    cx.simulate_keystrokes("down space");
    wait_until(cx, &view, "the text preview", previewed);
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    pointer_onto_card(cx);
    after_idle(cx);
    assert!(
        cursor_visible(cx),
        "resting on a text preview leaves the pointer alone"
    );
}

/// A pause keeps the controls: whoever paused likely wants them.
#[gpui::test]
fn paused_video_keeps_its_controls(cx: &mut TestAppContext) {
    let (view, cx, shell) = controls_shown(cx);
    shell.send_video(VideoEvent::State {
        playing: false,
        ended: false,
        position_ms: 10_000,
    });
    wait_until(cx, &view, "paused", |v| {
        video_state(v) == Some(VideoUiState::Paused)
    });
    pointer_onto_card(cx);
    pointer_off_card(cx);
    after_linger(cx);
    assert!(controls_bounds(cx).is_some(), "paused: they stay");
}

/// While the seek bar is held (a real press on it, the pointer carried off the card), the
/// controls stay.
#[gpui::test]
fn dragging_the_seek_bar_keeps_the_controls(cx: &mut TestAppContext) {
    let (_view, cx, _shell) = controls_shown(cx);
    pointer_onto_card(cx);
    let seek = cx.debug_bounds("ql-video-seek").expect("the seek bar");
    let on = point(
        seek.origin.x + seek.size.width / 2.,
        seek.origin.y + seek.size.height / 2.,
    );
    cx.simulate_mouse_down(on, MouseButton::Left, Modifiers::none());
    let stage = cx.debug_bounds("ql-stage").expect("the stage");
    let off = point(stage.origin.x - px(40.), stage.origin.y);
    cx.simulate_mouse_move(off, Some(MouseButton::Left), Modifiers::none());
    cx.run_until_parked();
    after_linger(cx);
    assert!(
        controls_bounds(cx).is_some(),
        "a hold on the seek bar keeps them"
    );
    cx.simulate_mouse_up(off, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
}

/// The drag seeks as it goes: the picture follows the thumb in samples (a seek flushes the
/// decoder, so a move inside the sample window only moves the time), and the release lands on
/// the exact spot.
#[gpui::test]
fn dragging_the_seek_bar_seeks_the_picture(cx: &mut TestAppContext) {
    let (view, cx, shell) = controls_shown(cx);
    let seek = cx.debug_bounds("ql-video-seek").expect("the seek bar");
    // The slider's own mapping: the knob's radius at either end lies outside the track.
    let at = |share: f32| {
        point(
            seek.origin.x + seek.size.width * share,
            seek.origin.y + seek.size.height / 2.,
        )
    };
    let fraction =
        |x: Pixels| ((x - seek.origin.x - px(9.)) / (seek.size.width - px(18.))).clamp(0., 1.);
    let when = |share: f32| (f64::from(fraction(at(share).x)) * 90_000.).round() as u64;
    let mid = at(0.5);
    let three_quarters = at(0.75);
    let near_the_end = at(0.9);

    // A press goes there at once: the thumb, the time, and the picture.
    shell.clear_video_commands();
    cx.simulate_mouse_down(mid, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    assert!(
        view.update(cx, |v, _| v.video_seek_drag.get()),
        "the bar is held"
    );
    assert!(
        view.update(cx, |v, _| v.video_controls.drag.is_none()),
        "a press on the seek bar does not start a drag of the bar itself"
    );
    assert_eq!(
        shell.video_commands_after_start(),
        [VideoCommand::Seek(45_000)],
        "the press seeks the picture to the thumb"
    );
    assert_eq!(view.update(cx, |v, _| video_position(v)), Some(45_000));
    assert!(
        view.update(cx, |v, _| v.video_seek_sample.get()) == Some(45_000),
        "the sampled seek waits for its picture"
    );

    // Inside the sample window the pointer moves the time but not the decoder: a second flush
    // that soon would only stutter the picture.
    shell.clear_video_commands();
    cx.simulate_mouse_move(three_quarters, Some(MouseButton::Left), Modifiers::none());
    cx.run_until_parked();
    assert_eq!(
        view.update(cx, |v, _| video_position(v)),
        Some(when(0.75)),
        "the thumb and the time follow at once"
    );
    assert!(
        shell.video_commands_after_start().is_empty(),
        "the sample window holds the next seek back"
    );

    // Past it but still without a picture, the next seek waits: sampling faster than the decoder
    // would throw away pictures that were about to be shown.
    view.update(cx, |v, _| {
        v.video_seek_sent
            .set(std::time::Instant::now().checked_sub(std::time::Duration::from_millis(200)));
    });
    let four_fifths = at(0.8);
    cx.simulate_mouse_move(four_fifths, Some(MouseButton::Left), Modifiers::none());
    cx.run_until_parked();
    assert!(
        shell.video_commands_after_start().is_empty(),
        "the seek still waiting for its picture holds the next one back"
    );

    // Its picture arrives: the drag may seek again.
    shell.send_video(VideoEvent::Frame {
        image: crate::media::bgra_to_render_image(4, 2, vec![0x40; 32]).expect("a frame"),
        position_ms: 45_000,
    });
    cx.run_until_parked();
    assert!(view.update(cx, |v, _| v.video_seek_sample.get()).is_none());
    shell.clear_video_commands();
    cx.simulate_mouse_move(near_the_end, Some(MouseButton::Left), Modifiers::none());
    cx.run_until_parked();
    assert_eq!(
        shell.video_commands_after_start(),
        [VideoCommand::Seek(when(0.9))],
        "a sampled seek carries the picture on"
    );

    // Let go: the exact spot, even inside a sample window, and the next drag starts unsampled.
    shell.clear_video_commands();
    cx.simulate_mouse_up(near_the_end, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    assert_eq!(
        shell.video_commands_after_start(),
        [VideoCommand::Seek(when(0.9))],
        "the release lands the drag"
    );
    assert!(!view.update(cx, |v, _| v.video_seek_drag.get()));
    assert!(
        view.update(cx, |v, _| v.video_seek_sent.get().is_none()),
        "the next drag samples from its first move"
    );
    assert!(view.update(cx, |v, _| v.video_seek_sample.get()).is_none());
}

/// A drag that outruns the seek bar: held outside the bar and the bar it sits in, the progress
/// still follows the pointer's x (clamped at either end), and a release out there ends the drag
/// where it was let go.
#[gpui::test]
fn dragging_the_seek_bar_follows_outside_it_and_releases_there(cx: &mut TestAppContext) {
    let (view, cx, shell) = controls_shown(cx);
    pointer_onto_card(cx);
    let seek = cx.debug_bounds("ql-video-seek").expect("the seek bar");
    let stage = cx.debug_bounds("ql-stage").expect("the stage");
    let mid = point(
        seek.origin.x + seek.size.width / 2.,
        seek.origin.y + seek.size.height / 2.,
    );
    // Over the picture, well above the floating bar: outside the seek bar and its bar.
    let away_y = stage.origin.y + stage.size.height / 4.;
    let left_out = point(seek.origin.x - px(80.), away_y);
    let right_out = point(seek.origin.x + seek.size.width + px(80.), away_y);

    cx.simulate_mouse_down(mid, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    assert!(view.update(cx, |v, _| v.video_seek_drag.get()));

    // Held past the left end, the time goes to the start and the drag goes on.
    cx.simulate_mouse_move(left_out, Some(MouseButton::Left), Modifiers::none());
    cx.run_until_parked();
    assert_eq!(view.update(cx, |v, _| video_position(v)), Some(0));
    assert!(
        view.update(cx, |v, _| v.video_seek_drag.get()),
        "held outside the bar: the drag is still on"
    );

    // Past the right end: the end of the video.
    cx.simulate_mouse_move(right_out, Some(MouseButton::Left), Modifiers::none());
    cx.run_until_parked();
    assert_eq!(view.update(cx, |v, _| video_position(v)), Some(90_000));
    assert!(view.update(cx, |v, _| v.video_seek_drag.get()));
    assert!(
        controls_bounds(cx).is_some(),
        "the controls stay while the drag is away from the bar"
    );

    // Let go outside: the drag ends and lands on the spot under the pointer.
    shell.clear_video_commands();
    cx.simulate_mouse_up(right_out, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    assert!(
        !view.update(cx, |v, _| v.video_seek_drag.get()),
        "released outside the bar: the drag is over"
    );
    assert_eq!(view.update(cx, |v, _| video_position(v)), Some(90_000));
    assert_eq!(
        shell.video_commands_after_start(),
        [VideoCommand::Seek(90_000)],
        "the release lands where the pointer was outside the bar"
    );
}

/// A key brings the controls back and restarts the linger.
#[gpui::test]
fn a_key_brings_the_controls_back(cx: &mut TestAppContext) {
    let (view, cx, shell) = controls_shown(cx);
    pointer_onto_card(cx);
    pointer_off_card(cx);
    after_linger(cx);
    assert!(controls_bounds(cx).is_none());
    cx.simulate_keystrokes("p");
    wait_until(cx, &view, "paused by the key", |v| {
        video_state(v) == Some(VideoUiState::Paused)
    });
    assert!(controls_bounds(cx).is_some(), "a key shows them again");
    // And a key that leaves them playing restarts the linger: gone again after it.
    shell.clear_video_commands();
    cx.simulate_keystrokes("p");
    wait_until(cx, &view, "playing again", |v| {
        video_state(v) == Some(VideoUiState::Playing)
    });
    assert!(controls_bounds(cx).is_some());
    after_linger(cx);
    assert!(
        controls_bounds(cx).is_none(),
        "then the linger runs its course"
    );
}

/// The bar's empty space (between the play button and the time) is a handle: a press there drags
/// the bar, and it stays where it's let go, remembered in the settings.
#[gpui::test]
fn the_controls_can_be_dragged_out_of_the_way(cx: &mut TestAppContext) {
    let (_view, cx, _shell) = controls_shown(cx);
    pointer_onto_card(cx);
    let before = controls_bounds(cx).expect("the controls");
    let stage = cx.debug_bounds("ql-stage").expect("the stage");
    assert_eq!(
        before.size.width,
        Explorer::video_controls_size_for_test().width,
        "the fixed size is the drawn size"
    );
    // Bottom center by default.
    let center = before.origin.x + before.size.width / 2.;
    let stage_center = stage.origin.x + stage.size.width / 2.;
    assert!(
        (center - stage_center).abs() <= px(1.),
        "bottom center: {center:?} vs {stage_center:?}"
    );
    let bottom = before.origin.y + before.size.height;
    let stage_bottom = stage.origin.y + stage.size.height - crate::theme::s_8();
    assert!(
        (bottom - stage_bottom).abs() <= px(1.),
        "at the bottom: {bottom:?} vs {stage_bottom:?}"
    );

    // The gap right of the play button: not the button, not the time label.
    let handle = point(
        before.origin.x + crate::theme::h_ctl() + crate::theme::s_2() + px(2.),
        before.origin.y + before.size.height / 2.,
    );
    let to = handle + point(px(-180.), px(-200.));
    cx.simulate_mouse_down(handle, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::none());
    cx.run_until_parked();
    let mid = controls_bounds(cx).expect("still drawn while dragging");
    assert_eq!(
        mid.origin,
        before.origin + point(px(-180.), px(-200.)),
        "follows the pointer"
    );
    cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    let after = controls_bounds(cx).expect("stays where it was let go");
    assert_eq!(after.origin, mid.origin);
    let pos = cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx)
            .read(cx)
            .settings
            .video_controls_pos
    });
    assert!(
        pos.is_some_and(|[x, y]| x < 500 && y < 900),
        "remembered: {pos:?}"
    );
}

/// Dragged past an edge, the bar stops inside the stage with its margin.
#[gpui::test]
fn a_dragged_bar_stays_inside_the_stage(cx: &mut TestAppContext) {
    let (_view, cx, _shell) = controls_shown(cx);
    pointer_onto_card(cx);
    let before = controls_bounds(cx).expect("the controls");
    let stage = cx.debug_bounds("ql-stage").expect("the stage");
    let margin = crate::theme::s_8();
    let handle = |bar: Bounds<Pixels>| {
        point(
            bar.origin.x + crate::theme::h_ctl() + crate::theme::s_2() + px(2.),
            bar.origin.y + bar.size.height / 2.,
        )
    };
    // Into the stage's top-left corner: the stage is what tracks the drag, so the pointer has
    // to stay on it for the bar to reach the margin.
    cx.simulate_mouse_down(handle(before), MouseButton::Left, Modifiers::none());
    let corner = stage.origin + point(px(1.), px(1.));
    cx.simulate_mouse_move(corner, Some(MouseButton::Left), Modifiers::none());
    cx.run_until_parked();
    cx.simulate_mouse_up(corner, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    let top_left = controls_bounds(cx).expect("the controls");
    let near = stage.origin + point(margin, margin);
    assert!(
        (top_left.origin.x - near.x).abs() <= px(1.)
            && (top_left.origin.y - near.y).abs() <= px(1.),
        "stopped at the near margin: {:?} vs {near:?}",
        top_left.origin
    );
    // And the far corner.
    cx.simulate_mouse_down(handle(top_left), MouseButton::Left, Modifiers::none());
    // A few pixels in from the corner: on the very edge the pointer may hit nothing.
    let beyond = stage.bottom_right() - point(px(6.), px(6.));
    cx.simulate_mouse_move(beyond, Some(MouseButton::Left), Modifiers::none());
    cx.run_until_parked();
    cx.simulate_mouse_up(beyond, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    let bottom_right = controls_bounds(cx).expect("the controls");
    let far = bottom_right.origin + point(bottom_right.size.width, bottom_right.size.height);
    let far_expected = stage.bottom_right() - point(margin, margin);
    assert!(
        (far.x - far_expected.x).abs() <= px(1.) && (far.y - far_expected.y).abs() <= px(1.),
        "stopped at the far margin: {far:?} vs {far_expected:?}"
    );
}

/// Where the bar was put survives closing and opening Quick Look again.
#[gpui::test]
fn a_dragged_bar_stays_where_it_was_put(cx: &mut TestAppContext) {
    let (view, cx, shell) = controls_shown(cx);
    pointer_onto_card(cx);
    let before = controls_bounds(cx).expect("the controls");
    let handle = point(
        before.origin.x + crate::theme::h_ctl() + crate::theme::s_2() + px(2.),
        before.origin.y + before.size.height / 2.,
    );
    let to = handle + point(px(0.), px(-250.));
    cx.simulate_mouse_down(handle, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::none());
    cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    let put = controls_bounds(cx).expect("the controls").origin;

    cx.simulate_keystrokes("escape");
    wait_until(cx, &view, "closed", |v| !v.quick_look);
    // Past the closing ghost, which still draws the card's selectors.
    cx.executor()
        .advance_clock(crate::motion::EXIT + Duration::from_millis(100));
    cx.run_until_parked();
    pointer_off_card(cx);
    cx.simulate_keystrokes("space");
    wait_until(cx, &view, "the second player", |_| {
        shell.video_opens.lock().len() == 2
    });
    shell.send_video(VideoEvent::Ready(meta(90_000)));
    wait_until(cx, &view, "playing", |v| {
        video_state(v) == Some(VideoUiState::Playing)
    });
    let again = controls_bounds(cx).expect("the controls").origin;
    assert_eq!(again, put, "where it was put");
}

/// A double click on the handle puts the bar back at the bottom center and forgets the spot.
#[gpui::test]
fn a_double_click_puts_the_bar_back(cx: &mut TestAppContext) {
    let (_view, cx, _shell) = controls_shown(cx);
    pointer_onto_card(cx);
    let home = controls_bounds(cx).expect("the controls").origin;
    let handle = point(
        home.x + crate::theme::h_ctl() + crate::theme::s_2() + px(2.),
        home.y + px(10.),
    );
    let to = handle + point(px(-100.), px(-100.));
    cx.simulate_mouse_down(handle, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::none());
    cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    let moved = controls_bounds(cx).expect("the controls").origin;
    assert_ne!(moved, home, "moved first");
    assert!(
        cx.update(|_, cx| crate::settings::SettingsStore::global(cx)
            .read(cx)
            .settings
            .video_controls_pos)
            .is_some()
    );

    let handle = point(moved.x + crate::theme::h_ctl() + px(2.), moved.y + px(10.));
    cx.simulate_click(handle, Modifiers::none());
    // `simulate_click` presses once; a double click is the second press carrying the count.
    cx.simulate_event(MouseDownEvent {
        position: handle,
        modifiers: Modifiers::none(),
        button: MouseButton::Left,
        click_count: 2,
        first_mouse: false,
    });
    cx.simulate_event(MouseUpEvent {
        position: handle,
        modifiers: Modifiers::none(),
        button: MouseButton::Left,
        click_count: 2,
    });
    cx.run_until_parked();
    assert_eq!(
        controls_bounds(cx).expect("the controls").origin,
        home,
        "back home"
    );
    assert_eq!(
        cx.update(|_, cx| crate::settings::SettingsStore::global(cx)
            .read(cx)
            .settings
            .video_controls_pos),
        None,
        "and forgotten"
    );
}

/// A portrait video's controls sit in a strip under the picture: nothing to cover, nothing to drag,
/// so they never fade.
#[gpui::test]
fn a_portrait_video_keeps_its_controls(cx: &mut TestAppContext) {
    let (view, cx, shell) = playing("clip.mp4", cx);
    shell.send_video(VideoEvent::Ready(portrait_meta(90_000)));
    wait_until(cx, &view, "the portrait card", |v| {
        video_meta(v).is_some_and(|m| m.height > m.width)
    });
    pointer_onto_card(cx);
    after_idle(cx);
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("ql-video-bar").is_some(),
        "the strip is there"
    );
    assert!(
        cx.debug_bounds("ql-video-controls").is_some(),
        "and the controls in it"
    );
}

// ───────────────────────── Speed ─────────────────────────

/// The speeds the menu lists, in order, and the name each row is found by.
const SPEEDS: [(f64, &str); 8] = [
    (0.25, "0.25"),
    (0.5, "0.5"),
    (0.75, "0.75"),
    (1.0, "1"),
    (1.25, "1.25"),
    (1.5, "1.5"),
    (1.75, "1.75"),
    (2.0, "2"),
];

/// A speed as the chip and the menu show it ("1.5×").
fn speed_text(rate: f64) -> String {
    format!("{rate}\u{d7}")
}

/// A right-click on Quick Look's picture: a portrait card's own picture box, else the stage.
fn right_click_picture(cx: &mut VisualTestContext) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let picture = cx
        .debug_bounds("ql-video-picture")
        .or_else(|| cx.debug_bounds("ql-video"))
        .expect("the picture");
    let at = picture.center();
    cx.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(at, MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
}

/// The speed menu's window, drawn: it is a window of its own, as the text boxes' menus are.
fn speed_menu(cx: &mut VisualTestContext) -> VisualTestContext {
    let popups = cx.update(|_, cx| crate::popup::open_popups(cx));
    assert_eq!(popups.len(), 1, "the speed menu is a window of its own");
    let mut menu = VisualTestContext::from_window(popups[0].into(), &cx.cx);
    menu.update(|window, _| window.refresh());
    menu.run_until_parked();
    menu
}

/// Where the menu draws the row of the speed named `label` (`0.5`, `1`, `1.5` …).
fn speed_row(menu: &mut VisualTestContext, label: &str) -> Bounds<Pixels> {
    let selector: &'static str = Box::leak(format!("ql-video-rate-{label}").into_boxed_str());
    menu.debug_bounds(selector)
        .unwrap_or_else(|| panic!("no row for speed {label}"))
}

/// Picks the speed named `label` from the open menu.
fn choose_speed(label: &str, cx: &mut VisualTestContext) {
    let mut menu = speed_menu(cx);
    let row = speed_row(&mut menu, label);
    menu.simulate_click(row.center(), Modifiers::none());
    cx.run_until_parked();
}

/// A right-click on the picture opens the speed menu: every speed, the one playing checked, each
/// row drawn in a window of its own.
#[gpui::test]
fn right_click_shows_the_speed_menu(cx: &mut TestAppContext) {
    let _prefs = VIDEO_PREFS.lock();
    crate::prefs::set_video_rate(1.0);
    let (view, cx, shell) = playing("clip.mp4", cx);
    shell.send_video(VideoEvent::Ready(meta(90_000)));
    wait_until(cx, &view, "playing", |v| {
        video_state(v) == Some(VideoUiState::Playing)
    });

    right_click_picture(cx);
    let rows = view
        .update(cx, |v, _| v.video_rate_menu_rows_for_test())
        .expect("the speed menu is open");
    let expected: Vec<(f64, bool)> = SPEEDS
        .iter()
        .map(|(speed, _)| (*speed, (*speed - 1.0).abs() < 0.005))
        .collect();
    assert_eq!(rows, expected, "eight speeds, the one playing checked");
    let mut menu = speed_menu(cx);
    for (_, label) in SPEEDS {
        speed_row(&mut menu, label);
    }
    crate::prefs::set_video_rate(1.0);
}

/// The menu names the keys it answers to: loop's L, the speed pair, and the frame-step line under
/// the presets, which is not a selectable row.
#[gpui::test]
fn the_video_menu_labels_its_keys(cx: &mut TestAppContext) {
    let _prefs = VIDEO_PREFS.lock();
    let (view, cx, shell) = playing("clip.mp4", cx);
    shell.send_video(VideoEvent::Ready(meta(90_000)));
    wait_until(cx, &view, "playing", |v| {
        video_state(v) == Some(VideoUiState::Playing)
    });
    right_click_picture(cx);
    let mut menu = speed_menu(cx);
    assert!(
        menu.debug_bounds("ql-video-loop-keys").is_some(),
        "the loop row shows its key"
    );
    assert!(
        menu.debug_bounds("ql-video-speed-keys").is_some(),
        "the speed heading shows the pair"
    );
    let frame = menu
        .debug_bounds("ql-video-frame-step")
        .expect("the frame-step line is drawn");
    let last = speed_row(&mut menu, "2");
    assert!(
        frame.origin.y > last.origin.y,
        "the frame-step line follows the presets"
    );
    let rows = view
        .update(cx, |v, _| v.video_rate_menu_rows_for_test())
        .expect("the speed menu is open");
    assert_eq!(rows.len(), SPEEDS.len(), "the static line is not a row");
}

/// Choosing a speed sends it to the player and keeps it for the next video; the chip shows what
/// the player reports, not what was asked for.
#[gpui::test]
fn choosing_a_speed_sends_it_and_is_kept(cx: &mut TestAppContext) {
    let _prefs = VIDEO_PREFS.lock();
    crate::prefs::set_video_rate(1.0);
    let (view, cx, shell) = folder(vec![file("a.mp4", 4096), file("b.mp4", 4096)], cx);
    cx.simulate_keystrokes("down space");
    wait_until(cx, &view, "the player", |v| {
        v.video_player_ready_for_test() && video_state(v).is_some()
    });
    shell.send_video(VideoEvent::Ready(meta(90_000)));
    wait_until(cx, &view, "playing", |v| {
        video_state(v) == Some(VideoUiState::Playing)
    });
    assert_eq!(
        view.update(cx, |v, _| v.video_rate_chip_text_for_test()),
        speed_text(1.0),
        "the chip shows the speed it opened at"
    );
    shell.clear_video_commands();

    right_click_picture(cx);
    choose_speed("1.5", cx);
    assert_eq!(shell.video_commands(), [VideoCommand::SetRate(1.5)]);
    assert!(
        (crate::prefs::video_rate() - 1.5).abs() < 0.005,
        "kept for the next video"
    );
    assert!(
        view.update(cx, |v, _| v.video_rate_menu_rows_for_test())
            .is_none(),
        "choosing closes the menu"
    );
    assert!(
        cx.update(|_, cx| crate::popup::open_popups(cx)).is_empty(),
        "and takes its window with it"
    );

    // Only the player's own report moves the chip.
    assert_eq!(
        view.update(cx, |v, _| v.video_rate_chip_text_for_test()),
        speed_text(1.0),
        "still the speed it reported"
    );
    shell.send_video(VideoEvent::Rate(1.5));
    wait_until(cx, &view, "the speed the player reports", |v| {
        v.video_rate_chip_text_for_test() == speed_text(1.5)
    });

    // The next video opens at the speed this one was left at.
    cx.simulate_keystrokes("down");
    wait_until(cx, &view, "the next player", |_| {
        shell.video_opens.lock().len() == 2
    });
    let (_, options) = shell.video_opens.lock()[1].clone();
    assert!(
        (options.rate - 1.5).abs() < 0.005,
        "opened at the speed last chosen: {options:?}"
    );
    crate::prefs::set_video_rate(1.0);
}

/// A speed chosen before the player is ready goes first: the video never plays a moment at the
/// speed it was opened at.
#[gpui::test]
fn changing_speed_while_starting(cx: &mut TestAppContext) {
    let _prefs = VIDEO_PREFS.lock();
    crate::prefs::set_video_rate(1.0);
    let (view, cx, shell) = playing("clip.mp4", cx);
    assert_eq!(
        view.update(cx, |v, _| video_state(v)),
        Some(VideoUiState::Starting),
        "nothing reported yet"
    );

    right_click_picture(cx);
    choose_speed("2", cx);
    assert_eq!(
        shell.video_commands(),
        [VideoCommand::SetRate(2.0)],
        "sent at once, before the file is ready"
    );
    shell.send_video(VideoEvent::Ready(meta(90_000)));
    wait_until(cx, &view, "playing", |v| {
        video_state(v) == Some(VideoUiState::Playing)
    });
    assert_eq!(
        shell.video_commands(),
        [VideoCommand::SetRate(2.0), VideoCommand::Play],
        "the speed is set before playback starts"
    );
    crate::prefs::set_video_rate(1.0);
}

/// The engine is the only source of the speed on screen: its report moves the chip and the menu's
/// check, whatever was asked for.
#[gpui::test]
fn rate_event_moves_check_and_chip(cx: &mut TestAppContext) {
    let _prefs = VIDEO_PREFS.lock();
    crate::prefs::set_video_rate(1.0);
    let (view, cx, shell) = playing("clip.mp4", cx);
    shell.send_video(VideoEvent::Ready(meta(90_000)));
    wait_until(cx, &view, "playing", |v| {
        video_state(v) == Some(VideoUiState::Playing)
    });
    shell.send_video(VideoEvent::Rate(0.75));
    wait_until(cx, &view, "the speed the player reports", |v| {
        v.video_rate_chip_text_for_test() == speed_text(0.75)
    });
    assert!(
        (crate::prefs::video_rate() - 1.0).abs() < 0.005,
        "no speed was chosen: the report alone moved it"
    );
    // The bar's width is fixed before it is laid out, so the chip's widest label must fit it.
    let bar = controls_bounds(cx).expect("the controls");
    let chip = cx.debug_bounds("ql-video-rate-chip").expect("the chip");
    assert!(
        chip.right() <= bar.right(),
        "0.75× fits the fixed bar: {chip:?} in {bar:?}"
    );

    right_click_picture(cx);
    let rows = view
        .update(cx, |v, _| v.video_rate_menu_rows_for_test())
        .expect("the speed menu is open");
    let checked: Vec<f64> = rows.iter().filter(|(_, on)| *on).map(|(r, _)| *r).collect();
    assert_eq!(checked, [0.75], "the speed playing is the one checked");
    crate::prefs::set_video_rate(1.0);
}

/// A press beside the menu closes it and nothing else: the scrim is over Quick Look's veil, so the
/// card stays and the picture is neither played nor paused.
#[gpui::test]
fn a_press_beside_the_menu_closes_it(cx: &mut TestAppContext) {
    let _prefs = VIDEO_PREFS.lock();
    crate::prefs::set_video_rate(1.0);
    let (view, cx, shell) = playing("clip.mp4", cx);
    shell.send_video(VideoEvent::Ready(meta(90_000)));
    wait_until(cx, &view, "playing", |v| {
        video_state(v) == Some(VideoUiState::Playing)
    });
    right_click_picture(cx);
    assert!(
        view.update(cx, |v, _| v.video_rate_menu_rows_for_test())
            .is_some(),
        "the menu is open"
    );
    shell.clear_video_commands();

    // A corner of the window: over the scrim, well outside the menu's own window.
    cx.simulate_click(point(px(8.), px(8.)), Modifiers::none());
    cx.run_until_parked();
    assert!(
        view.update(cx, |v, _| v.video_rate_menu_rows_for_test())
            .is_none(),
        "a press outside closes the menu"
    );
    assert!(
        view.update(cx, |v, _| v.quick_look),
        "Quick Look stays, even though the press went over its veil"
    );
    assert!(
        shell.video_commands().is_empty(),
        "no play or pause: {:?}",
        shell.video_commands()
    );
    crate::prefs::set_video_rate(1.0);
}

/// Esc closes the menu and leaves Quick Look open; the next Esc closes Quick Look.
#[gpui::test]
fn escape_closes_the_menu_first(cx: &mut TestAppContext) {
    let _prefs = VIDEO_PREFS.lock();
    crate::prefs::set_video_rate(1.0);
    let (view, cx, shell) = playing("clip.mp4", cx);
    shell.send_video(VideoEvent::Ready(meta(90_000)));
    wait_until(cx, &view, "playing", |v| {
        video_state(v) == Some(VideoUiState::Playing)
    });
    right_click_picture(cx);
    assert!(
        view.update(cx, |v, _| v.video_rate_menu_rows_for_test())
            .is_some(),
        "the menu is open"
    );

    cx.simulate_keystrokes("escape");
    assert!(
        view.update(cx, |v, _| v.video_rate_menu_rows_for_test())
            .is_none(),
        "Esc closes the menu"
    );
    assert!(view.update(cx, |v, _| v.quick_look), "Quick Look stays");
    assert!(
        view.update(cx, |v, _| v.video_session.is_some()),
        "and its player too"
    );

    cx.simulate_keystrokes("escape");
    assert!(
        !view.update(cx, |v, _| v.quick_look),
        "the next Esc closes Quick Look"
    );
    crate::prefs::set_video_rate(1.0);
}

/// A video that can't be played has no speeds to choose: the picture and its notice, no menu.
#[gpui::test]
fn unsupported_video_has_no_speed_menu(cx: &mut TestAppContext) {
    let (view, cx, shell) = playing("clip.mp4", cx);
    wait_until(cx, &view, "Windows' frame", |v| {
        video_frames(v).is_some_and(|frames| frames.poster.is_some())
    });
    shell.send_video(VideoEvent::Error(String::from("no decoder")));
    wait_until(cx, &view, "the notice", |v| {
        video_state(v) == Some(VideoUiState::Unsupported)
    });
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("ql-video-unsupported").is_some(),
        "the notice is over the picture"
    );

    right_click_picture(cx);
    assert!(
        cx.update(|_, cx| crate::popup::open_popups(cx)).is_empty(),
        "no menu over a video that can't be played"
    );
    assert!(
        view.update(cx, |v, _| v.video_rate_menu_rows_for_test())
            .is_none()
    );
}

/// A portrait video takes a speed too: its picture is the right-click target, and the chip sits
/// in the strip under it.
#[gpui::test]
fn a_portrait_video_takes_a_speed(cx: &mut TestAppContext) {
    let _prefs = VIDEO_PREFS.lock();
    crate::prefs::set_video_rate(1.0);
    let (view, cx, shell) = playing("clip.mp4", cx);
    shell.send_video(VideoEvent::Ready(portrait_meta(90_000)));
    wait_until(cx, &view, "the portrait card", |v| {
        video_meta(v).is_some_and(|m| m.height > m.width)
    });
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("ql-video-rate-chip").is_some(),
        "the chip is in the strip's bar"
    );

    right_click_picture(cx);
    assert!(
        view.update(cx, |v, _| v.video_rate_menu_rows_for_test())
            .is_some(),
        "the menu opens over the tall card"
    );
    crate::prefs::set_video_rate(1.0);
}

/// The speed chip opens the same menu where it was clicked, and its press never reaches the
/// picture: no play, no pause, no drag of the bar.
#[gpui::test]
fn the_chip_opens_the_menu(cx: &mut TestAppContext) {
    let _prefs = VIDEO_PREFS.lock();
    crate::prefs::set_video_rate(1.0);
    let (view, cx, shell) = playing("clip.mp4", cx);
    shell.send_video(VideoEvent::Ready(meta(90_000)));
    wait_until(cx, &view, "playing", |v| {
        video_state(v) == Some(VideoUiState::Playing)
    });
    shell.clear_video_commands();
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let chip = cx
        .debug_bounds("ql-video-rate-chip")
        .expect("the speed chip");
    let at = chip.center();
    cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();

    assert!(
        view.update(cx, |v, _| v.video_rate_menu_rows_for_test())
            .is_some(),
        "the chip opens the menu"
    );
    assert!(
        shell.video_commands().is_empty(),
        "not a play or pause: {:?}",
        shell.video_commands()
    );
    crate::prefs::set_video_rate(1.0);
}

// ───────────────────────── Volume ─────────────────────────

/// The speaker's box on the drawn controls.
fn speaker_bounds(cx: &mut VisualTestContext) -> Bounds<Pixels> {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    cx.debug_bounds("ql-video-mute").expect("the speaker")
}

/// The volume panel's box, if it is drawn.
fn volume_panel_bounds(cx: &mut VisualTestContext) -> Option<Bounds<Pixels>> {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    cx.debug_bounds("ql-video-volume-panel")
}

/// The pointer onto the speaker and the wait for the panel to open.
fn open_volume_panel(cx: &mut VisualTestContext) {
    let at = speaker_bounds(cx).center();
    cx.simulate_mouse_move(at, None, Modifiers::none());
    cx.executor()
        .advance_clock(Duration::from_millis(120) + Duration::from_millis(40));
    cx.run_until_parked();
    assert!(volume_panel_bounds(cx).is_some(), "the panel opened");
}

/// Past the close delay and the fade.
fn after_volume_close_delay(cx: &mut VisualTestContext) {
    cx.executor().advance_clock(
        Duration::from_millis(250) + crate::motion::EXIT + Duration::from_millis(60),
    );
    cx.run_until_parked();
}

/// Resting on the speaker opens a narrow panel right above it after a moment; off both, it
/// lingers and goes, while the bar itself stays.
#[gpui::test]
fn hovering_the_speaker_opens_the_volume_panel_above_it(cx: &mut TestAppContext) {
    let (_view, cx, _shell) = controls_shown(cx);
    pointer_onto_card(cx);
    let at = speaker_bounds(cx).center();
    cx.simulate_mouse_move(at, None, Modifiers::none());
    assert!(
        volume_panel_bounds(cx).is_none(),
        "not before the delay has passed"
    );
    cx.executor()
        .advance_clock(Duration::from_millis(120) + Duration::from_millis(40));
    cx.run_until_parked();
    let panel = volume_panel_bounds(cx).expect("the panel after the delay");
    let speaker = speaker_bounds(cx);
    assert!(
        (panel.center().x - speaker.center().x).abs() <= px(1.),
        "centered on the speaker: {panel:?} over {speaker:?}"
    );
    let gap = speaker.top() - panel.bottom();
    assert!(
        (gap - crate::theme::s_6()).abs() <= px(1.),
        "a small gap above the speaker: {gap:?}"
    );
    assert!(
        panel.size.width >= crate::theme::scaled_px(24.)
            && panel.size.width <= crate::theme::scaled_px(32.),
        "a narrow hit area: {:?}",
        panel.size
    );

    // Off the speaker and the panel: it lingers, then goes; the bar itself stays.
    pointer_onto_card(cx);
    assert!(volume_panel_bounds(cx).is_some(), "not at once: it lingers");
    after_volume_close_delay(cx);
    assert!(
        volume_panel_bounds(cx).is_none(),
        "gone after the delay, nothing over the picture"
    );
    assert!(controls_bounds(cx).is_some(), "the bar is still there");
}

/// A hold on the volume slider keeps the panel open even with the pointer carried off the card;
/// let go and away, it closes.
#[gpui::test]
fn dragging_the_volume_slider_keeps_the_panel_open(cx: &mut TestAppContext) {
    let _prefs = VIDEO_PREFS.lock();
    crate::prefs::set_video_volume(0.5);
    crate::prefs::set_video_muted(false);
    let (_view, cx, _shell) = controls_shown(cx);
    open_volume_panel(cx);
    let slider = cx
        .debug_bounds("ql-video-volume-slider")
        .expect("the volume slider");
    let at = slider.center();
    cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    let stage = cx.debug_bounds("ql-stage").expect("the stage");
    let off = point(stage.origin.x - px(40.), stage.origin.y);
    cx.simulate_mouse_move(off, Some(MouseButton::Left), Modifiers::none());
    after_linger(cx);
    assert!(
        volume_panel_bounds(cx).is_some(),
        "a hold on the volume slider keeps the panel"
    );
    cx.simulate_mouse_up(off, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    after_volume_close_delay(cx);
    assert!(
        volume_panel_bounds(cx).is_none(),
        "let go and away: it closes"
    );
    crate::prefs::set_video_volume(1.0);
}

/// A click on the speaker mutes and keeps the volume for coming back; the next click brings that
/// volume back unmuted.
#[gpui::test]
fn clicking_the_speaker_mutes_and_restores_the_volume(cx: &mut TestAppContext) {
    let _prefs = VIDEO_PREFS.lock();
    crate::prefs::set_video_volume(0.7);
    crate::prefs::set_video_muted(false);
    let (_view, cx, shell) = controls_shown(cx);
    shell.clear_video_commands();
    let at = speaker_bounds(cx).center();
    cx.simulate_click(at, Modifiers::none());
    cx.run_until_parked();
    assert!(crate::prefs::video_muted(), "muted by the click");
    assert!(
        (crate::prefs::video_volume() - 0.7).abs() < 1e-6,
        "the volume is kept for coming back"
    );
    assert_eq!(shell.video_commands(), [VideoCommand::SetMuted(true)]);

    cx.simulate_click(at, Modifiers::none());
    cx.run_until_parked();
    assert!(!crate::prefs::video_muted(), "unmuted by the next click");
    assert!((crate::prefs::video_volume() - 0.7).abs() < 1e-6);
    assert_eq!(
        shell.video_commands(),
        [
            VideoCommand::SetMuted(true),
            VideoCommand::SetVolume(0.7),
            VideoCommand::SetMuted(false),
        ]
    );
    crate::prefs::set_video_volume(1.0);
    crate::prefs::set_video_muted(false);
}

/// Dragged to 0, the volume is silence but no mute; the speaker then brings the last volume back.
#[gpui::test]
fn dragging_to_zero_and_clicking_brings_the_volume_back(cx: &mut TestAppContext) {
    let _prefs = VIDEO_PREFS.lock();
    crate::prefs::set_video_volume(0.7);
    crate::prefs::set_video_muted(false);
    let (_view, cx, shell) = controls_shown(cx);
    open_volume_panel(cx);
    let slider = cx
        .debug_bounds("ql-video-volume-slider")
        .expect("the volume slider");
    let bottom = point(slider.center().x, slider.bottom() - px(2.));
    cx.simulate_mouse_down(bottom, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(bottom, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    assert_eq!(crate::prefs::video_volume(), 0., "dragged to silence");
    assert!(
        !crate::prefs::video_muted(),
        "silence by the slider is not a mute"
    );

    shell.clear_video_commands();
    let at = speaker_bounds(cx).center();
    cx.simulate_click(at, Modifiers::none());
    cx.run_until_parked();
    assert!(
        (crate::prefs::video_volume() - 0.7).abs() < 1e-6,
        "the speaker brings the last volume back"
    );
    assert!(!crate::prefs::video_muted());
    assert_eq!(
        shell.video_commands(),
        [VideoCommand::SetVolume(0.7)],
        "no mute was on to lift"
    );
    crate::prefs::set_video_volume(1.0);
}

/// The wheel over the speaker turns the volume by one step a notch, up for louder.
#[gpui::test]
fn wheel_on_the_speaker_turns_the_volume_by_five_percent(cx: &mut TestAppContext) {
    let _prefs = VIDEO_PREFS.lock();
    crate::prefs::set_video_volume(0.5);
    crate::prefs::set_video_muted(false);
    let (_view, cx, _shell) = controls_shown(cx);
    let at = speaker_bounds(cx).center();
    cx.simulate_mouse_move(at, None, Modifiers::none());
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let wheel = |cx: &mut VisualTestContext, lines: f32| {
        cx.simulate_event(ScrollEvent {
            position: at,
            delta: ScrollDelta::Lines(point(0., lines)),
            modifiers: Modifiers::none(),
            ..ScrollEvent::default()
        });
        cx.run_until_parked();
    };
    wheel(cx, 1.);
    assert!(
        (crate::prefs::video_volume() - 0.55).abs() < 1e-6,
        "one notch up: {}",
        crate::prefs::video_volume()
    );
    wheel(cx, -1.);
    assert!(
        (crate::prefs::video_volume() - 0.5).abs() < 1e-6,
        "one notch down: {}",
        crate::prefs::video_volume()
    );
    crate::prefs::set_video_volume(1.0);
}

/// The wheel over the picture is the volume: a notch a step, fractions adding up, a percentage
/// pill for a moment, and the list under the card never moves.
#[gpui::test]
fn wheel_over_the_picture_turns_the_volume(cx: &mut TestAppContext) {
    let _prefs = VIDEO_PREFS.lock();
    crate::prefs::set_video_volume(0.5);
    crate::prefs::set_video_muted(false);
    let (view, cx, _shell) = controls_shown(cx);
    pointer_onto_card(cx);
    let at = cx.debug_bounds("ql-stage").expect("the stage").center();
    let cursor = view.read_with(cx, |v, _| v.cursor);
    let wheel = |cx: &mut VisualTestContext, delta: ScrollDelta| {
        cx.simulate_event(ScrollEvent {
            position: at,
            delta,
            modifiers: Modifiers::none(),
            ..ScrollEvent::default()
        });
        cx.run_until_parked();
    };
    wheel(cx, ScrollDelta::Lines(point(0., 1.)));
    assert!(
        (crate::prefs::video_volume() - 0.55).abs() < 1e-6,
        "one notch up: {}",
        crate::prefs::video_volume()
    );
    assert!(
        cx.debug_bounds("ql-video-volume-osd").is_some(),
        "the percentage over the picture"
    );
    wheel(cx, ScrollDelta::Pixels(point(px(0.), px(24.))));
    assert!(
        (crate::prefs::video_volume() - 0.55).abs() < 1e-6,
        "half a notch is kept, not applied"
    );
    wheel(cx, ScrollDelta::Pixels(point(px(0.), px(24.))));
    assert!(
        (crate::prefs::video_volume() - 0.60).abs() < 1e-6,
        "the second half makes the notch: {}",
        crate::prefs::video_volume()
    );
    assert_eq!(
        view.read_with(cx, |v, _| v.cursor),
        cursor,
        "the wheel never reaches the list under the card"
    );

    cx.executor()
        .advance_clock(Duration::from_millis(1_200) + Duration::from_millis(80));
    cx.run_until_parked();
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("ql-video-volume-osd").is_none(),
        "the pill said its part"
    );
    crate::prefs::set_video_volume(1.0);
}

/// Turning the volume up while muted is a request to hear it: the mute is lifted, after the
/// volume it was raised to.
#[gpui::test]
fn raising_the_volume_lifts_the_mute(cx: &mut TestAppContext) {
    let _prefs = VIDEO_PREFS.lock();
    crate::prefs::set_video_volume(0.5);
    crate::prefs::set_video_muted(false);
    let (_view, cx, shell) = controls_shown(cx);
    cx.simulate_keystrokes("m");
    cx.run_until_parked();
    assert!(crate::prefs::video_muted());
    shell.clear_video_commands();

    pointer_onto_card(cx);
    let at = cx.debug_bounds("ql-stage").expect("the stage").center();
    cx.simulate_event(ScrollEvent {
        position: at,
        delta: ScrollDelta::Lines(point(0., 1.)),
        modifiers: Modifiers::none(),
        ..ScrollEvent::default()
    });
    cx.run_until_parked();
    assert!(!crate::prefs::video_muted(), "no longer muted");
    assert!(
        (crate::prefs::video_volume() - 0.55).abs() < 1e-6,
        "the notch was applied: {}",
        crate::prefs::video_volume()
    );
    assert_eq!(
        shell.video_commands(),
        [VideoCommand::SetVolume(0.55), VideoCommand::SetMuted(false)],
        "the volume first, then the mute let go"
    );
    crate::prefs::set_video_volume(1.0);
    crate::prefs::set_video_muted(false);
}
#[gpui::test]
fn the_volume_panel_drops_below_a_bar_at_the_stages_top(cx: &mut TestAppContext) {
    let (_view, cx, _shell) = controls_shown(cx);
    pointer_onto_card(cx);
    let before = controls_bounds(cx).expect("the controls");
    let stage = cx.debug_bounds("ql-stage").expect("the stage");
    let handle = point(
        before.origin.x + crate::theme::h_ctl() + crate::theme::s_2() + px(2.),
        before.origin.y + before.size.height / 2.,
    );
    cx.simulate_mouse_down(handle, MouseButton::Left, Modifiers::none());
    let corner = stage.origin + point(px(1.), px(1.));
    cx.simulate_mouse_move(corner, Some(MouseButton::Left), Modifiers::none());
    cx.run_until_parked();
    cx.simulate_mouse_up(corner, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    open_volume_panel(cx);
    let speaker = speaker_bounds(cx);
    let panel = volume_panel_bounds(cx).expect("the panel");
    let gap = panel.top() - speaker.bottom();
    assert!(
        (gap - crate::theme::s_6()).abs() <= px(1.),
        "the panel leaves downward: {panel:?} under {speaker:?}"
    );
}

// ───────────────────────── Theater and fullscreen ─────────────────────────

/// The Quick Look card as drawn.
fn card_bounds(cx: &mut VisualTestContext) -> Bounds<Pixels> {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    cx.debug_bounds("quick-look").expect("the card")
}

/// The window, as the test sized it.
fn viewport(cx: &mut VisualTestContext) -> gpui::Size<Pixels> {
    cx.update(|window, _| window.viewport_size())
}

fn window_fullscreen(cx: &mut VisualTestContext) -> bool {
    cx.update(|window, _| window.is_fullscreen())
}

fn look_mode(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> LookMode {
    view.update(cx, |v, _| v.look_mode)
}

/// T turns the card into the window — title bar kept, key hints gone — and back.
#[gpui::test]
fn t_fills_the_window_and_gives_the_card_back(cx: &mut TestAppContext) {
    let (view, cx, _shell) = controls_shown(cx);
    pointer_onto_card(cx);
    let plain = card_bounds(cx);
    cx.simulate_keystrokes("t");
    let full = card_bounds(cx);
    assert_eq!(look_mode(&view, cx), LookMode::Theater);
    assert_eq!(full.size, viewport(cx), "the card is the window");
    assert!(
        plain.size.width < full.size.width,
        "wider than the plain card"
    );
    assert!(
        cx.debug_bounds("ql-footer").is_none(),
        "no key hints in theater"
    );
    assert!(
        cx.debug_bounds("ql-header").is_some(),
        "the title bar stays"
    );

    cx.simulate_keystrokes("t");
    let back = card_bounds(cx);
    assert_eq!(look_mode(&view, cx), LookMode::Normal);
    assert_eq!(back.size, plain.size, "the plain card is back");
    assert!(
        cx.debug_bounds("ql-footer").is_some(),
        "the key hints are back"
    );
}

/// Theater and fullscreen give the stage a shape of its own. The picture is fitted inside it
/// whole — bars where the ratios differ — instead of being sized by its own ratio past the
/// stage and cut off at the bottom.
#[gpui::test]
fn a_filled_stage_shows_the_whole_picture(cx: &mut TestAppContext) {
    let (view, cx, shell) = playing("clip.mp4", cx);
    let mut squarish = meta(90_000);
    squarish.width = 640;
    squarish.height = 480;
    shell.send_video(VideoEvent::Ready(squarish));
    wait_until(cx, &view, "the size", |v| {
        video_state(v) == Some(VideoUiState::Playing)
    });
    shell.send_video(VideoEvent::Frame {
        image: crate::media::bgra_to_render_image(640, 480, vec![0x40; 640 * 480 * 4])
            .expect("a frame"),
        position_ms: 0,
    });
    wait_until(cx, &view, "the picture", |v| {
        video_frames(v).is_some_and(|frames| frames.live.is_some())
    });
    cx.simulate_keystrokes("t");
    assert_eq!(look_mode(&view, cx), LookMode::Theater);
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let stage = cx.debug_bounds("ql-stage").expect("the stage");
    let picture = cx.debug_bounds("ql-video-fit").expect("the picture's box");
    assert!(
        picture.size.height <= stage.size.height + px(1.)
            && picture.size.width <= stage.size.width + px(1.),
        "the picture is inside the stage: {picture:?} in {stage:?}"
    );
    let ratio = picture.size.width / picture.size.height;
    assert!(
        (ratio - 4. / 3.).abs() < 0.01,
        "the picture keeps its own ratio: {ratio}"
    );
}

/// A card that fills the window hides the list and the preview pane, so while it is up neither is
/// built: a playing video repaints the window at its own frame rate, and every row rebuilt under
/// the card is work nobody sees — what made a long video drag the whole window down.
#[gpui::test]
fn theater_stops_building_the_list_it_hides(cx: &mut TestAppContext) {
    let (view, cx, _shell) = controls_shown(cx);
    pointer_onto_card(cx);
    assert!(
        cx.debug_bounds("row-0").is_some(),
        "the plain card sits over the list"
    );
    assert!(
        cx.debug_bounds("paper").is_some(),
        "and the list's paper is around it"
    );
    cx.simulate_keystrokes("t");
    assert_eq!(look_mode(&view, cx), LookMode::Theater);
    assert!(cx.debug_bounds("quick-look").is_some(), "the card is up");
    assert!(
        cx.debug_bounds("row-0").is_none(),
        "the rows under it are not built"
    );
    assert!(
        cx.debug_bounds("paper").is_some(),
        "the paper and the list's own element stay: the keys go to the list"
    );
    cx.simulate_keystrokes("t");
    assert_eq!(look_mode(&view, cx), LookMode::Normal);
    assert!(
        cx.debug_bounds("row-0").is_some(),
        "the plain card brings the list back"
    );
}

/// The card's empty frame drags the window: the title's right half and the footer's middle are
/// caption areas, and they never cover the name or the buttons. In theater the whole title part
/// is one, and fullscreen (the card is the window's content there) has none.
#[gpui::test]
fn the_cards_empty_frame_drags_the_window(cx: &mut TestAppContext) {
    let (view, cx, _shell) = controls_shown(cx);
    pointer_onto_card(cx);
    assert!(
        cx.debug_bounds("ql-header-drag").is_none(),
        "the name's half is no title bar"
    );
    let bar = cx
        .debug_bounds("ql-header-static")
        .expect("the normal card's header");
    let frame = cx
        .debug_bounds("ql-header-frame")
        .expect("the empty half beside the name");
    let name = cx.debug_bounds("ql-name").expect("the name");
    let open = cx.debug_bounds("ql-open").expect("Open");
    assert!(
        frame.left() >= name.right(),
        "a press on the name still renames: {frame:?} beside {name:?}"
    );
    assert!(
        frame.right() <= open.left(),
        "a press on the buttons still clicks them: {frame:?} before {open:?}"
    );
    assert_eq!(frame.right(), bar.right(), "it runs to the buttons' side");
    assert_eq!(frame.size.height, bar.size.height, "the whole bar's height");

    let footer = cx.debug_bounds("ql-footer").expect("the footer");
    let footer_frame = cx
        .debug_bounds("ql-footer-frame")
        .expect("the footer's empty middle");
    let hints = cx.debug_bounds("ql-hints").expect("the key hints");
    let prev = cx
        .debug_bounds("ql-prev-item")
        .expect("the previous button");
    assert!(
        footer_frame.left() >= hints.right(),
        "the hints stay clickable: {footer_frame:?} after {hints:?}"
    );
    assert!(
        footer_frame.right() <= prev.left(),
        "the step buttons stay clickable: {footer_frame:?} before {prev:?}"
    );
    assert_eq!(
        footer_frame.size.height, footer.size.height,
        "the whole bar's height"
    );

    cx.simulate_keystrokes("t");
    assert_eq!(look_mode(&view, cx), LookMode::Theater);
    let header = cx.debug_bounds("ql-header").expect("the header");
    let drag = cx
        .debug_bounds("ql-header-drag")
        .expect("the theater header's drag area");
    assert_eq!(
        drag.origin.x, header.origin.x,
        "it starts at the bar's edge"
    );
    assert_eq!(
        drag.size.height, header.size.height,
        "the whole bar is grabbable"
    );
    let open = cx.debug_bounds("ql-open").expect("Open");
    assert!(
        drag.right() < open.left(),
        "the buttons are outside it: {drag:?} {open:?}"
    );
    assert!(
        cx.debug_bounds("ql-header-static").is_none(),
        "the drag area replaces the static one"
    );
    assert!(
        cx.debug_bounds("ql-header-frame").is_none(),
        "the whole title part is the caption there"
    );
    assert!(
        cx.debug_bounds("ql-footer-frame").is_none(),
        "no footer in the theater"
    );

    // A press on the bar is Quick Look's, not the veil's: the card stays open.
    cx.simulate_click(drag.center(), Modifiers::none());
    cx.run_until_parked();
    assert!(
        view.update(cx, |v, _| v.quick_look),
        "a press on the title bar leaves Quick Look"
    );

    cx.simulate_keystrokes("f11");
    assert_eq!(
        look_mode(&view, cx),
        LookMode::Fullscreen { from_theater: true }
    );
    assert!(
        cx.debug_bounds("ql-header-drag").is_none(),
        "fullscreen has no draggable title bar"
    );
    assert!(cx.debug_bounds("ql-header-static").is_some());
}

/// F puts the window itself fullscreen and back; F11 does the same, and the mode that was left
/// (normal or theater) is the one returned to.
#[gpui::test]
fn f_and_f11_toggle_the_system_fullscreen(cx: &mut TestAppContext) {
    let (view, cx, _shell) = controls_shown(cx);
    pointer_onto_card(cx);
    cx.simulate_keystrokes("f");
    assert!(window_fullscreen(cx), "the window is fullscreen");
    assert_eq!(
        look_mode(&view, cx),
        LookMode::Fullscreen {
            from_theater: false
        }
    );
    assert_eq!(card_bounds(cx).size, viewport(cx), "the card fills it");

    cx.simulate_keystrokes("f");
    assert!(!window_fullscreen(cx), "and back out");
    assert_eq!(look_mode(&view, cx), LookMode::Normal);

    // Entered from the theater card, it comes back to the theater.
    cx.simulate_keystrokes("t");
    cx.simulate_keystrokes("f11");
    assert!(window_fullscreen(cx), "F11 works the same");
    assert_eq!(
        look_mode(&view, cx),
        LookMode::Fullscreen { from_theater: true }
    );
    cx.simulate_keystrokes("f11");
    assert!(!window_fullscreen(cx));
    assert_eq!(look_mode(&view, cx), LookMode::Theater);
}

/// The two buttons in the bar do what T and F do.
#[gpui::test]
fn the_mode_buttons_toggle_theater_and_fullscreen(cx: &mut TestAppContext) {
    let (view, cx, _shell) = controls_shown(cx);
    pointer_onto_card(cx);
    let theater = cx
        .debug_bounds("ql-video-theater")
        .expect("the theater button");
    cx.simulate_click(theater.center(), Modifiers::none());
    cx.run_until_parked();
    assert_eq!(
        look_mode(&view, cx),
        LookMode::Theater,
        "the theater button"
    );
    let theater = cx
        .debug_bounds("ql-video-theater")
        .expect("the theater button");
    cx.simulate_click(theater.center(), Modifiers::none());
    cx.run_until_parked();
    assert_eq!(look_mode(&view, cx), LookMode::Normal);

    let full = cx
        .debug_bounds("ql-video-fullscreen")
        .expect("the fullscreen button");
    cx.simulate_click(full.center(), Modifiers::none());
    cx.run_until_parked();
    assert!(window_fullscreen(cx), "the fullscreen button");
    assert_eq!(
        look_mode(&view, cx),
        LookMode::Fullscreen {
            from_theater: false
        }
    );
}

/// Entering fullscreen starts the controls' countdown even when the pointer is nowhere near the
/// card; moving over the fullscreen picture brings the controls and the floating header back.
#[gpui::test]
fn fullscreen_entry_starts_the_controls_countdown(cx: &mut TestAppContext) {
    let (view, cx, _shell) = controls_shown(cx);
    pointer_off_card(cx);
    assert!(
        controls_bounds(cx).is_some(),
        "the card still has its controls"
    );
    cx.simulate_keystrokes("f");
    assert!(window_fullscreen(cx));
    settle_video_resize(cx, &view);
    assert!(
        controls_bounds(cx).is_some(),
        "the key shows the controls while entering"
    );
    assert!(
        cx.debug_bounds("ql-header").is_some(),
        "the fullscreen header shows with them"
    );
    // The pointer may start over the fullscreen card (idle countdown) or stay off it (linger);
    // either way the controls go by themselves without another mouse move.
    after_idle(cx);
    assert!(
        controls_bounds(cx).is_none(),
        "and they hide without another mouse move"
    );
    assert!(
        cx.debug_bounds("ql-header").is_none(),
        "the floating header hides with them"
    );
    let stage = cx.debug_bounds("ql-stage").expect("the stage");
    cx.simulate_mouse_move(stage.center(), None, Modifiers::none());
    cx.run_until_parked();
    assert!(
        controls_bounds(cx).is_some(),
        "moving over the picture brings them back"
    );
    assert!(
        cx.debug_bounds("ql-header").is_some(),
        "and the floating header with them"
    );
    after_idle(cx);
    assert!(
        controls_bounds(cx).is_none(),
        "and resting fades them again"
    );
    assert!(cx.debug_bounds("ql-header").is_none());
}

/// A fullscreen video's title bar is not a row in the card: the stage and picture start at the
/// top of the screen, behind the header when the controls show it. The header shows and hides
/// with the controls. The theater keeps its title bar in the layout above the stage.
#[gpui::test]
fn fullscreen_video_header_floats_without_taking_layout(cx: &mut TestAppContext) {
    let (view, cx, _shell) = controls_shown(cx);
    pointer_onto_card(cx);
    cx.simulate_keystrokes("f");
    assert!(window_fullscreen(cx));
    settle_video_resize(cx, &view);
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let card = cx.debug_bounds("quick-look").expect("the card");
    let stage = cx.debug_bounds("ql-stage").expect("the stage");
    let video = cx.debug_bounds("ql-video").expect("the video");
    assert_eq!(
        stage.origin.y, card.origin.y,
        "the stage reaches the top of the card"
    );
    assert_eq!(
        stage.size.height, card.size.height,
        "and takes the card's whole height"
    );
    assert_eq!(
        video.origin.y, card.origin.y,
        "the video reaches the top of the card"
    );
    assert_eq!(video.size.height, card.size.height, "and its whole height");
    let header = cx
        .debug_bounds("ql-header")
        .expect("the floating header is shown with the controls");
    assert_eq!(
        header.origin.y, card.origin.y,
        "the header floats at the top edge, over the picture"
    );
    assert!(
        header.bottom() > stage.origin.y,
        "the header overlaps the stage rather than pushing it down: {header:?} vs {stage:?}"
    );

    after_idle(cx);
    assert!(controls_bounds(cx).is_none(), "the controls hid");
    assert!(
        cx.debug_bounds("ql-header").is_none(),
        "the floating header hid with them"
    );
    let stage = cx.debug_bounds("ql-stage").expect("the stage stays");
    assert_eq!(stage.origin.y, card.origin.y, "still no header row");
    assert_eq!(stage.size.height, card.size.height);

    cx.simulate_mouse_move(stage.center(), None, Modifiers::none());
    cx.run_until_parked();
    assert!(controls_bounds(cx).is_some(), "the controls came back");
    assert!(
        cx.debug_bounds("ql-header").is_some(),
        "and the floating header with them"
    );

    // The theater is the window with its title bar kept as a row above the stage.
    cx.simulate_keystrokes("escape");
    assert_eq!(look_mode(&view, cx), LookMode::Normal);
    cx.simulate_keystrokes("t");
    assert_eq!(look_mode(&view, cx), LookMode::Theater);
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let card = cx.debug_bounds("quick-look").expect("the theater card");
    let header = cx.debug_bounds("ql-header").expect("the theater header");
    let stage = cx.debug_bounds("ql-stage").expect("the theater stage");
    assert_eq!(header.origin.y, card.origin.y);
    assert_eq!(
        header.bottom(),
        stage.origin.y,
        "the theater header keeps its row above the stage"
    );
}

/// A portrait video keeps its control strip on the windowed card, but in fullscreen it fills the
/// stage with pillarbox bars and floats its controls over the picture like any other video; the
/// controls fade and come back on pointer movement.
#[gpui::test]
fn fullscreen_portrait_video_floats_and_fades_its_controls(cx: &mut TestAppContext) {
    let (view, cx, shell) = playing("tall.mp4", cx);
    shell.send_video(VideoEvent::Ready(portrait_meta(90_000)));
    shell.send_video(VideoEvent::State {
        playing: true,
        ended: false,
        position_ms: 1_000,
    });
    shell.send_video(VideoEvent::Frame {
        image: crate::media::bgra_to_render_image(540, 960, vec![0x40; 540 * 960 * 4])
            .expect("a portrait frame"),
        position_ms: 1_000,
    });
    wait_until(cx, &view, "playing a portrait video", |v| {
        video_state(v) == Some(VideoUiState::Playing)
            && video_meta(v).is_some_and(|meta| meta.height > meta.width)
            && video_frames(v).is_some_and(|frames| frames.live.is_some())
    });
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("ql-video-bar").is_some(),
        "on the card a portrait video keeps its strip"
    );

    cx.simulate_keystrokes("f");
    assert!(window_fullscreen(cx));
    settle_video_resize(cx, &view);
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("ql-video-bar").is_none(),
        "no strip on the full screen: the controls float over the picture"
    );
    let stage = cx.debug_bounds("ql-stage").expect("the stage");
    let picture = cx.debug_bounds("ql-video-fit").expect("the picture's box");
    assert!(
        picture.size.height <= stage.size.height + px(1.)
            && picture.size.width <= stage.size.width + px(1.),
        "the picture is inside the full-screen stage: {picture:?} in {stage:?}"
    );
    let ratio = picture.size.width / picture.size.height;
    assert!(
        (ratio - 1080. / 1920.).abs() < 0.02,
        "pillarboxed, not cropped: {ratio}"
    );
    let controls = controls_bounds(cx).expect("the controls start shown");
    assert!(
        controls.origin.y + controls.size.height <= stage.origin.y + stage.size.height + px(1.),
        "the floating bar sits in the stage: {controls:?} in {stage:?}"
    );
    after_idle(cx);
    assert!(
        controls_bounds(cx).is_none(),
        "the fullscreen controls fade by themselves"
    );
    assert!(
        cx.debug_bounds("ql-header").is_none(),
        "the floating header fades with the controls"
    );
    let stage = cx.debug_bounds("ql-stage").expect("the stage");
    cx.simulate_mouse_move(stage.center(), None, Modifiers::none());
    cx.run_until_parked();
    assert!(
        controls_bounds(cx).is_some(),
        "and come back when the pointer moves"
    );
    assert!(
        cx.debug_bounds("ql-header").is_some(),
        "with the floating header"
    );
}

/// F11 reaches Quick Look's video from the title row's search box too, not only while the file
/// list holds focus; F11 again leaves the fullscreen back to the plain card.
#[gpui::test]
fn fullscreen_shortcut_works_from_the_title_row_focus(cx: &mut TestAppContext) {
    let (view, cx, _shell) = controls_shown(cx);
    cx.simulate_keystrokes("ctrl-f");
    cx.run_until_parked();
    assert!(
        cx.update(|window, cx| view.read(cx).filter_focused_for_test(window, cx)),
        "the search box took focus out of the list"
    );
    cx.simulate_keystrokes("f11");
    assert!(
        window_fullscreen(cx),
        "F11 reaches the video preview from the title row context"
    );
    assert_eq!(
        look_mode(&view, cx),
        LookMode::Fullscreen {
            from_theater: false
        }
    );
    cx.simulate_keystrokes("f11");
    assert!(!window_fullscreen(cx), "and leaves it again");
    assert_eq!(look_mode(&view, cx), LookMode::Normal);
}

/// Fullscreen decodes for the whole stage, and when the window really grows to the monitor the
/// settled resize re-opens the video at the larger box as before.
#[gpui::test]
fn fullscreen_refreshes_the_video_box_for_the_screen(cx: &mut TestAppContext) {
    let (view, cx, shell) = controls_shown(cx);
    pointer_onto_card(cx);
    cx.simulate_keystrokes("f");
    assert!(window_fullscreen(cx));
    settle_video_resize(cx, &view);
    let want = view.read_with(cx, |v, _| v.video_frame_size_for_test());
    let opened = view.read_with(cx, |v, _| v.video_open_box_for_test());
    assert_eq!(
        opened,
        Some(want),
        "the mode change opened the player for the full-screen stage"
    );
    let before = shell.video_opens.lock().last().expect("a player").1.max_w;
    let opens = shell.video_opens.lock().len();

    cx.simulate_resize(gpui::size(px(1920.), px(1080.)));
    cx.update(|window, cx| view.update(cx, |v, cx| v.before_render_for_test(window, cx)));
    cx.run_until_parked();
    assert!(
        view.read_with(cx, |v, _| v.video_resize_pending_for_test()),
        "the window's growth schedules the settled re-open"
    );
    cx.executor()
        .advance_clock(Duration::from_millis(320) + Duration::from_millis(40));
    wait_until(cx, &view, "the fullscreen-sized player", |_| {
        shell.video_opens.lock().len() > opens
    });
    let after = shell.video_opens.lock().last().expect("a player").1.max_w;
    assert!(
        after > before,
        "re-opened wider for the monitor: {before} -> {after}"
    );
    let want = view.read_with(cx, |v, _| v.video_frame_size_for_test());
    assert_eq!(
        view.read_with(cx, |v, _| v.video_open_box_for_test()),
        Some(want),
        "the replacement records the fullscreen-sized box"
    );
}

/// Esc gives up the screen first, then the window, and only then Quick Look itself.
#[gpui::test]
fn escape_unwinds_fullscreen_then_theater(cx: &mut TestAppContext) {
    let (view, cx, _shell) = controls_shown(cx);
    pointer_onto_card(cx);
    cx.simulate_keystrokes("t");
    cx.simulate_keystrokes("f");
    assert!(window_fullscreen(cx));
    cx.simulate_keystrokes("escape");
    assert!(!window_fullscreen(cx), "Esc leaves fullscreen first");
    assert_eq!(look_mode(&view, cx), LookMode::Theater);
    assert!(view.update(cx, |v, _| v.quick_look), "the card stays");

    cx.simulate_keystrokes("escape");
    assert_eq!(look_mode(&view, cx), LookMode::Normal);
    assert!(view.update(cx, |v, _| v.quick_look), "and stays again");

    cx.simulate_keystrokes("escape");
    assert!(
        !view.update(cx, |v, _| v.quick_look),
        "the third Esc closes Quick Look"
    );
}

/// A double click on the picture switches fullscreen — the window's fullscreen flag included —
/// and leaves playback alone; one click still plays or pauses, after the wait that tells the two
/// apart. Leaving fullscreen by double click returns to the mode it was entered from.
#[gpui::test]
fn double_click_switches_fullscreen_without_playing_or_pausing(cx: &mut TestAppContext) {
    let (view, cx, shell) = controls_shown(cx);
    pointer_onto_card(cx);
    shell.clear_video_commands();
    let at = cx.debug_bounds("ql-video").expect("the picture").center();
    cx.simulate_click(at, Modifiers::none());
    assert!(
        shell.video_commands().is_empty(),
        "the first click waits for a second"
    );
    cx.simulate_event(MouseDownEvent {
        position: at,
        modifiers: Modifiers::none(),
        button: MouseButton::Left,
        click_count: 2,
        first_mouse: false,
    });
    cx.simulate_event(MouseUpEvent {
        position: at,
        modifiers: Modifiers::none(),
        button: MouseButton::Left,
        click_count: 2,
    });
    cx.run_until_parked();
    assert!(window_fullscreen(cx), "a double click goes fullscreen");
    assert_eq!(
        look_mode(&view, cx),
        LookMode::Fullscreen {
            from_theater: false
        }
    );
    assert!(
        shell.video_commands().is_empty(),
        "and leaves playback alone: {:?}",
        shell.video_commands()
    );
    settle_video_resize(cx, &view);
    shell.clear_video_commands();

    // A second double click leaves fullscreen, back to the plain card.
    let at = cx.debug_bounds("ql-video").expect("the picture").center();
    cx.simulate_click(at, Modifiers::none());
    cx.simulate_event(MouseDownEvent {
        position: at,
        modifiers: Modifiers::none(),
        button: MouseButton::Left,
        click_count: 2,
        first_mouse: false,
    });
    cx.simulate_event(MouseUpEvent {
        position: at,
        modifiers: Modifiers::none(),
        button: MouseButton::Left,
        click_count: 2,
    });
    cx.run_until_parked();
    assert!(!window_fullscreen(cx), "a second double click leaves it");
    assert_eq!(look_mode(&view, cx), LookMode::Normal);
    assert!(
        shell.video_commands().is_empty(),
        "leaving fullscreen is not a play or pause: {:?}",
        shell.video_commands()
    );
    settle_video_resize(cx, &view);

    // From theater, the same double click enters fullscreen from there and returns to it.
    cx.simulate_keystrokes("t");
    cx.run_until_parked();
    assert_eq!(look_mode(&view, cx), LookMode::Theater);
    settle_video_resize(cx, &view);
    let at = cx.debug_bounds("ql-video").expect("the picture").center();
    cx.simulate_click(at, Modifiers::none());
    cx.simulate_event(MouseDownEvent {
        position: at,
        modifiers: Modifiers::none(),
        button: MouseButton::Left,
        click_count: 2,
        first_mouse: false,
    });
    cx.simulate_event(MouseUpEvent {
        position: at,
        modifiers: Modifiers::none(),
        button: MouseButton::Left,
        click_count: 2,
    });
    cx.run_until_parked();
    assert!(window_fullscreen(cx));
    assert_eq!(
        look_mode(&view, cx),
        LookMode::Fullscreen { from_theater: true }
    );
    settle_video_resize(cx, &view);
    let at = cx.debug_bounds("ql-video").expect("the picture").center();
    cx.simulate_click(at, Modifiers::none());
    cx.simulate_event(MouseDownEvent {
        position: at,
        modifiers: Modifiers::none(),
        button: MouseButton::Left,
        click_count: 2,
        first_mouse: false,
    });
    cx.simulate_event(MouseUpEvent {
        position: at,
        modifiers: Modifiers::none(),
        button: MouseButton::Left,
        click_count: 2,
    });
    cx.run_until_parked();
    assert!(!window_fullscreen(cx));
    assert_eq!(
        look_mode(&view, cx),
        LookMode::Theater,
        "back to the mode fullscreen was entered from"
    );

    // Back to the plain card; one click still plays or pauses once the wait is over.
    cx.simulate_keystrokes("t");
    cx.run_until_parked();
    assert_eq!(look_mode(&view, cx), LookMode::Normal);
    let at = cx.debug_bounds("ql-video").expect("the picture").center();
    // The refreshed layout may arm a debounced re-open; let it finish before the click so a
    // replacement player cannot start under the click and swallow it.
    settle_video_resize(cx, &view);
    shell.clear_video_commands();
    cx.simulate_click(at, Modifiers::none());
    assert!(
        view.read_with(cx, |v, _| v.video_click_pending_for_test()),
        "the single click is waiting for the double-click window"
    );
    assert!(
        shell.video_commands().is_empty(),
        "not before the wait: a second click could make it a double"
    );
    // Let the click's delayed task register its timer before the clock moves; under parallel
    // test load it may not be polled until after the advance otherwise.
    cx.run_until_parked();
    cx.executor()
        .advance_clock(Duration::from_millis(300) + Duration::from_millis(20));
    cx.run_until_parked();
    assert!(
        !view.read_with(cx, |v, _| v.video_click_pending_for_test()),
        "the delayed click has fired or been dropped"
    );
    assert_eq!(
        shell.video_commands(),
        [VideoCommand::Pause],
        "one click plays or pauses (state {:?}, opens {})",
        view.read_with(cx, |v, _| video_state(v)),
        shell.video_opens.lock().len()
    );
}

/// Closing Quick Look while fullscreen leaves the fullscreen window too, once the ghost is gone.
#[gpui::test]
fn closing_quick_look_in_fullscreen_leaves_it(cx: &mut TestAppContext) {
    let (view, cx, _shell) = controls_shown(cx);
    pointer_onto_card(cx);
    cx.simulate_keystrokes("f");
    assert!(window_fullscreen(cx));
    cx.simulate_keystrokes("space");
    assert!(!view.update(cx, |v, _| v.quick_look));
    for _ in 0..6 {
        if !window_fullscreen(cx) {
            break;
        }
        cx.executor().advance_clock(Duration::from_millis(200));
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }
    assert!(
        !window_fullscreen(cx),
        "the window is left behind with the card"
    );
    assert_eq!(look_mode(&view, cx), LookMode::Normal);
}

/// A fullscreen no preview is behind (another tab's was left there) can be left with Esc too.
#[gpui::test]
fn escape_leaves_a_fullscreen_with_no_preview(cx: &mut TestAppContext) {
    let (_view, cx, _shell) = folder(vec![file("notes.txt", 5)], cx);
    cx.update(|window, _| window.toggle_fullscreen());
    assert!(window_fullscreen(cx));
    cx.simulate_keystrokes("escape");
    assert!(
        !window_fullscreen(cx),
        "Esc leaves a fullscreen no preview owns"
    );
}

/// An image's Quick Look is not a video: theater and fullscreen still keep the title bar as a
/// row above the stage, as before.
#[gpui::test]
fn image_look_modes_keep_their_header_in_layout(cx: &mut TestAppContext) {
    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10"><rect width="20" height="10" fill="red"/></svg>"#;
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\pics", vec![file("pic.svg", svg.len() as u64)]);
    fs.set_content(Path::new(r"C:\pics\pic.svg"), svg.to_vec());
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\pics");
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    wait_until(cx, &view, "the folder", loaded(r"C:\pics"));
    cx.simulate_keystrokes("down space");
    wait_until(cx, &view, "the image", |v| {
        matches!(
            v.preview.as_ref().map(|p| &p.body),
            Some(PreviewBody::Image { .. })
        )
    });
    for mode in [
        LookMode::Theater,
        LookMode::Fullscreen {
            from_theater: false,
        },
    ] {
        view.update(cx, |v, cx| {
            v.look_mode = mode;
            cx.notify();
        });
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let card = cx.debug_bounds("quick-look").expect("the card");
        let header = cx.debug_bounds("ql-header").expect("the image's header");
        let stage = cx.debug_bounds("ql-stage").expect("the stage");
        assert_eq!(header.origin.y, card.origin.y, "{mode:?}");
        assert_eq!(
            header.bottom(),
            stage.origin.y,
            "the image's header keeps its row in {mode:?}"
        );
    }
}

/// The footer is gone in theater and fullscreen: the header's chevrons step items there, and do
/// nothing at either end. The normal card keeps the footer's own buttons.
#[gpui::test]
fn the_header_steps_items_in_immersive_modes(cx: &mut TestAppContext) {
    let (view, cx, shell) = folder(vec![file("a.mp4", 4096), file("b.mp4", 4096)], cx);
    view.update(cx, |v, cx| v.select_index(0, cx));
    cx.run_until_parked();
    cx.simulate_keystrokes("space");
    wait_until(cx, &view, "the player", |v| {
        v.video_player_ready_for_test() && video_state(v).is_some()
    });
    shell.send_video(VideoEvent::Ready(meta(90_000)));
    wait_until(cx, &view, "playing", |v| {
        video_state(v) == Some(VideoUiState::Playing)
    });
    let shown = |cx: &mut VisualTestContext, id: &'static str| {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        cx.debug_bounds(id)
    };
    assert!(
        shown(cx, "ql-header-next").is_none(),
        "the normal card keeps the footer's buttons"
    );
    assert!(shown(cx, "ql-next-item").is_some());

    cx.simulate_keystrokes("t");
    cx.run_until_parked();
    assert!(shown(cx, "ql-footer").is_none(), "no footer in the theater");
    // The theater grows the stage, which may re-open the same video for more pixels; that is
    // not a step.
    settle_video_resize(cx, &view);
    let baseline = shell.video_opens.lock().len();
    let current = |cx: &mut VisualTestContext| {
        view.read_with(cx, |v, _| {
            v.preview
                .as_ref()
                .map(|preview| preview.entry.name.to_string())
        })
    };
    assert_eq!(current(cx).as_deref(), Some("a.mp4"));

    let prev = shown(cx, "ql-header-prev").expect("previous in the header");
    cx.simulate_click(prev.center(), Modifiers::none());
    cx.run_until_parked();
    assert_eq!(
        shell.video_opens.lock().len(),
        baseline,
        "nothing before the first item"
    );
    assert_eq!(current(cx).as_deref(), Some("a.mp4"));

    let next = shown(cx, "ql-header-next").expect("next in the header");
    cx.simulate_click(next.center(), Modifiers::none());
    wait_until(cx, &view, "the next video's player", |_| {
        shell.video_opens.lock().len() == baseline + 1
    });
    assert_eq!(current(cx).as_deref(), Some("b.mp4"));

    let next = shown(cx, "ql-header-next").expect("next at the last item");
    cx.simulate_click(next.center(), Modifiers::none());
    cx.run_until_parked();
    assert_eq!(
        shell.video_opens.lock().len(),
        baseline + 1,
        "nothing after the last item"
    );
    assert_eq!(current(cx).as_deref(), Some("b.mp4"));

    let prev = shown(cx, "ql-header-prev").expect("previous in the header");
    cx.simulate_click(prev.center(), Modifiers::none());
    wait_until(cx, &view, "the previous video's player", |_| {
        shell.video_opens.lock().len() == baseline + 2
    });
    assert_eq!(current(cx).as_deref(), Some("a.mp4"));

    cx.simulate_keystrokes("f");
    cx.run_until_parked();
    assert!(
        shown(cx, "ql-header-next").is_some(),
        "fullscreen keeps the header's chevrons"
    );
    assert!(window_fullscreen(cx));
}

// ───────────────────────── Subtitles and audio tracks ─────────────────────────

/// What the engine reports for a file with three audio tracks and two subtitles, one of each
/// selected.
fn tracks_fixture() -> crate::shell::VideoTrackList {
    use crate::shell::{VideoTrack, VideoTrackList};
    let track = |id: i64, name: &str, selected: bool| VideoTrack {
        id,
        name: name.into(),
        selected,
    };
    VideoTrackList {
        revision: 1,
        audio: vec![
            track(1, "English stereo", true),
            track(2, "AC-3 commentary", false),
            // Escaped: UI text in a locale table, and the guard in `tests` rejects CJK literals.
            track(3, "\u{56fd}\u{8bed} \u{5355}\u{58f0}\u{9053}", false),
        ],
        subtitles: vec![
            track(4, "Embedded SRT", false),
            track(5, "\u{5185}\u{5d4c} ASS \u{5b57}\u{5e55}", true),
        ],
    }
}

// ───────────────────────── Same-media re-open (the stage grew) ─────────────────────────

/// Grew the window so the stage needs more pixels than the open box decodes, then asked for the
/// re-open the way a mode change does.
fn grow_and_reopen(
    view: &Entity<Explorer>,
    cx: &mut VisualTestContext,
    shell: &FakeShell,
    width: f32,
) {
    cx.simulate_resize(gpui::size(px(width), px(800.)));
    view.update(cx, |v, cx| v.refresh_video_frame_size_for_test(cx));
    wait_until(cx, view, "the replacement player", |_| {
        shell.video_opens.lock().len() == 2
    });
}

/// A paused video re-opened for a larger stage keeps pausing, resumes at the exact picture and
/// re-attaches the external subtitle the user loaded.
#[gpui::test]
fn a_paused_reopen_keeps_pause_position_and_attachments(cx: &mut TestAppContext) {
    let (view, cx, shell) = playing("clip.mkv", cx);
    shell.send_video(VideoEvent::Ready(meta(90_000)));
    shell.send_video(VideoEvent::State {
        playing: false,
        ended: false,
        position_ms: 4_000,
    });
    wait_until(cx, &view, "paused", |v| {
        video_state(v) == Some(VideoUiState::Paused)
    });
    let gate = picker_gate(&shell);
    click_load_subtitle(&view, cx, &shell, 1);
    let subtitle = PathBuf::from(r"C:\clips\chosen.srt");
    gate.send(Ok(vec![subtitle.clone()])).unwrap();
    wait_until(cx, &view, "attached", |v| {
        v.video_controls.picker_completions == 1
    });
    shell.clear_video_commands();

    grow_and_reopen(&view, cx, &shell, 1_400.);
    wait_until(
        cx,
        &view,
        "the replacement player runs",
        Explorer::video_player_ready_for_test,
    );
    shell.clear_video_commands();
    shell.send_video(VideoEvent::Ready(meta(90_000)));
    wait_until(cx, &view, "paused again", |v| {
        video_position(v) == Some(4_000) && video_state(v) == Some(VideoUiState::Paused)
    });
    assert_eq!(
        shell.video_commands(),
        [
            VideoCommand::Seek(4_000),
            VideoCommand::Play,
            VideoCommand::Pause,
            VideoCommand::AttachSubtitle(subtitle),
        ],
        "same picture, still paused, subtitle re-attached"
    );
}

/// An explicit "Off" outranks the fresh host's sidecar autoload: the restored session hides
/// subtitles again instead of letting the engine reselect one.
#[gpui::test]
fn an_explicit_off_survives_a_reopen(cx: &mut TestAppContext) {
    let (view, cx, shell) = playing("clip.mkv", cx);
    shell.send_video(VideoEvent::Ready(meta(90_000)));
    shell.send_video(VideoEvent::Tracks(tracks_fixture()));
    wait_until(cx, &view, "the engine's tracks", |v| {
        v.current_video_tracks().selected_subtitle().is_some()
    });
    right_click_picture(cx);
    let mut menu = speed_menu(cx);
    let off = menu
        .debug_bounds("ql-video-subtitle-off")
        .expect("the Off row");
    menu.simulate_click(off.center(), Modifiers::none());
    cx.run_until_parked();

    grow_and_reopen(&view, cx, &shell, 1_400.);
    wait_until(
        cx,
        &view,
        "the replacement player runs",
        Explorer::video_player_ready_for_test,
    );
    shell.clear_video_commands();
    shell.send_video(VideoEvent::Ready(meta(90_000)));
    wait_until(cx, &view, "subtitles off again", |_| {
        shell
            .video_commands()
            .contains(&VideoCommand::SelectSubtitle(None))
    });
    shell.send_video(VideoEvent::Tracks(crate::shell::VideoTrackList {
        revision: 0,
        audio: tracks_fixture().audio,
        subtitles: tracks_fixture()
            .subtitles
            .into_iter()
            .map(|t| crate::shell::VideoTrack {
                selected: false,
                ..t
            })
            .collect(),
    }));
    wait_until(cx, &view, "no subtitle checked", |v| {
        v.current_video_tracks().selected_subtitle().is_none()
    });
}

/// The audio track chosen before a re-open is picked again on the new host by its description,
/// never by the old host's id.
#[gpui::test]
fn an_audio_choice_survives_a_reopen_by_description(cx: &mut TestAppContext) {
    let (view, cx, shell) = playing("clip.mkv", cx);
    shell.send_video(VideoEvent::Ready(meta(90_000)));
    shell.send_video(VideoEvent::Tracks(tracks_fixture()));
    wait_until(cx, &view, "the engine's tracks", |v| {
        v.current_video_tracks().audio.len() == 3
    });
    right_click_picture(cx);
    let mut menu = speed_menu(cx);
    let row = menu.debug_bounds("ql-video-audio-2").expect("the AC-3 row");
    menu.simulate_click(row.center(), Modifiers::none());
    cx.run_until_parked();

    grow_and_reopen(&view, cx, &shell, 1_400.);
    wait_until(
        cx,
        &view,
        "the replacement player runs",
        Explorer::video_player_ready_for_test,
    );
    shell.send_video(VideoEvent::Ready(meta(90_000)));
    shell.clear_video_commands();
    // The new host numbers its tracks differently; the description is the same.
    let mut fresh = tracks_fixture();
    fresh.revision = 0;
    for (offset, track) in fresh.audio.iter_mut().enumerate() {
        track.id += 10 + offset as i64;
        track.selected = offset == 0;
    }
    shell.send_video(VideoEvent::Tracks(fresh));
    // Old id 2 ("AC-3 commentary") was renumbered to 2 + (10 + 1).
    wait_until(cx, &view, "the same track again", |_| {
        shell
            .video_commands()
            .contains(&VideoCommand::SelectAudio(13))
    });
}

/// A same-session re-open near the end of the file still seeks exactly there; the "not worth
/// resuming" rule only trims a fresh item's remembered spot.
#[gpui::test]
fn a_reopen_near_the_end_still_resumes(cx: &mut TestAppContext) {
    let (view, cx, shell) = playing("clip.mkv", cx);
    shell.send_video(VideoEvent::Ready(meta(90_000)));
    shell.send_video(VideoEvent::State {
        playing: true,
        ended: false,
        position_ms: 88_500,
    });
    wait_until(cx, &view, "near the end", |v| {
        video_position(v) == Some(88_500)
    });

    grow_and_reopen(&view, cx, &shell, 1_400.);
    wait_until(
        cx,
        &view,
        "the replacement player runs",
        Explorer::video_player_ready_for_test,
    );
    shell.clear_video_commands();
    shell.send_video(VideoEvent::Ready(meta(90_000)));
    wait_until(cx, &view, "resumed near the end", |v| {
        video_position(v) == Some(88_500)
    });
    assert_eq!(
        shell.video_commands(),
        [VideoCommand::Seek(88_500), VideoCommand::Play]
    );
}

/// Any growth that makes the open box smaller than the stage re-opens: the picture is decoded at
/// the size it is shown at instead of being upscaled from a small preview.
#[gpui::test]
fn a_slightly_larger_stage_reopens_for_the_real_size(cx: &mut TestAppContext) {
    let (view, cx, shell) = playing("clip.mkv", cx);
    let (_, opened) = shell.video_opens.lock()[0].clone();
    grow_and_reopen(&view, cx, &shell, 1_210.);
    let (_, again) = shell.video_opens.lock()[1].clone();
    assert!(
        again.max_w > opened.max_w,
        "decoded wider for the larger stage: {opened:?} -> {again:?}"
    );
}

/// A resize drag changes the viewport every frame. The player must keep playing the old box until
/// the size settles, then re-open exactly once for the final stage, never once per pixel.
#[gpui::test]
fn a_resize_burst_reopens_once_when_it_settles(cx: &mut TestAppContext) {
    // Start small, so the burst has room to grow: a player opened on a big stage would already
    // decode the final box and nothing would need re-opening.
    let (view, cx, shell) = folder(vec![file("clip.mkv", 4096)], cx);
    cx.simulate_resize(gpui::size(px(900.), px(700.)));
    cx.update(|window, cx| view.update(cx, |v, cx| v.before_render_for_test(window, cx)));
    assert_eq!(
        view.read_with(cx, |v, _| v.screen_for_test().0.width),
        px(900.),
        "the small window is seen before the player opens"
    );
    cx.simulate_keystrokes("down space");
    wait_until(cx, &view, "the video player", |v| {
        v.video_player_ready_for_test() && video_state(v).is_some()
    });
    assert_eq!(shell.video_opens.lock().len(), 1, "one player to start");
    let (_, opened) = shell.video_opens.lock()[0].clone();
    assert!(opened.max_w < 2464, "started on a small stage: {opened:?}");
    for height in [820., 880., 940., 1_000.] {
        cx.simulate_resize(gpui::size(px(1_400.), px(height)));
        // The real window runs a render pass between viewport changes; that pass notices the
        // stage and schedules the settle.
        cx.update(|window, cx| view.update(cx, |v, cx| v.before_render_for_test(window, cx)));
        cx.run_until_parked();
    }
    assert_eq!(
        view.read_with(cx, |v, _| v.screen_for_test().0.width),
        px(1_400.),
        "the render pass followed the window to its final width"
    );
    assert_eq!(
        shell.video_opens.lock().len(),
        1,
        "nothing restarts while the window is still resizing"
    );
    // Let the settle task register its timer before the clock moves.
    cx.run_until_parked();
    assert!(
        view.read_with(cx, |v, _| v.video_resize_pending_for_test()),
        "the settle timer is registered"
    );
    let (want, before_box) = view.read_with(cx, |v, _| {
        (v.video_frame_size_for_test(), v.video_open_box_for_test())
    });
    assert!(
        want.0.max(want.1) > before_box.unwrap().0.max(before_box.unwrap().1),
        "the settled stage needs a bigger box: want {want:?}, open {before_box:?}, first {opened:?}"
    );
    cx.executor()
        .advance_clock(Duration::from_millis(320) + Duration::from_millis(40));
    wait_until(cx, &view, "the replacement player", |_| {
        shell.video_opens.lock().len() == 2
    });
    let (settled, open_box) = view.read_with(cx, |v, _| {
        (v.video_frame_size_for_test(), v.video_open_box_for_test())
    });
    assert_eq!(
        open_box,
        Some(want),
        "the replacement records the settled box (want {want:?}, open {open_box:?}, first {opened:?})"
    );
    let (_, again) = shell.video_opens.lock()[1].clone();
    assert_eq!(
        again.max_w,
        settled.0.max(settled.1),
        "the replacement decodes for the settled stage"
    );
}

/// Closing Quick Look while a grown stage waits to settle starts nothing behind the card.
#[gpui::test]
fn closing_quick_look_cancels_a_pending_resize(cx: &mut TestAppContext) {
    let (view, cx, shell) = playing("clip.mkv", cx);
    cx.simulate_resize(gpui::size(px(1_400.), px(800.)));
    view.update(cx, |v, cx| v.schedule_video_resize_for_test(cx));
    cx.simulate_keystrokes("space");
    assert!(
        !view.read_with(cx, |v, _| v.quick_look),
        "Quick Look closed"
    );
    cx.run_until_parked();
    cx.executor()
        .advance_clock(Duration::from_millis(320) + Duration::from_millis(40));
    cx.run_until_parked();
    assert_eq!(
        shell.video_opens.lock().len(),
        1,
        "no player started for a card that is gone"
    );
}

/// The camera makes the notes disappear: the tracked object settles at the bottom right.
#[gpui::test]
fn the_subtitle_chip_follows_the_engines_selection(cx: &mut TestAppContext) {
    let _prefs = VIDEO_PREFS.lock();
    let (view, cx, shell) = playing("clip.mkv", cx);
    shell.send_video(VideoEvent::Ready(meta(90_000)));
    wait_until(cx, &view, "the video", |v| {
        video_state(v) == Some(VideoUiState::Playing)
    });
    // Before any snapshot: a subtitle track exists as far as the UI knows, none is selected.
    assert!(
        view.read_with(cx, |v, _| v.current_video_tracks().subtitles.is_empty()),
        "no engine snapshot yet"
    );
    shell.send_video(VideoEvent::Tracks(tracks_fixture()));
    wait_until(cx, &view, "the engine's tracks", |v| {
        v.current_video_tracks().selected_subtitle().is_some()
    });
    let tracks = view.read_with(cx, |v, _| v.current_video_tracks());
    assert_eq!(
        tracks.audio.iter().find(|t| t.selected).map(|t| t.id),
        Some(1)
    );
    assert_eq!(tracks.selected_subtitle().map(|t| t.id), Some(5));
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("ql-video-subtitle-chip").is_some(),
        "the subtitle chip is in the bar"
    );
    // The bar's fixed width is decided before layout: the chip must fit inside it.
    let bar = controls_bounds(cx).expect("the controls");
    let chip = cx.debug_bounds("ql-video-subtitle-chip").expect("the chip");
    assert!(chip.right() <= bar.right(), "{chip:?} fits {bar:?}");
}

/// Choosing an audio track sends its engine id; the check mark moves only when the engine's own
/// snapshot says the selection changed.
#[gpui::test]
fn choosing_an_audio_track_waits_for_the_engine(cx: &mut TestAppContext) {
    let _prefs = VIDEO_PREFS.lock();
    let (view, cx, shell) = playing("clip.mkv", cx);
    shell.send_video(VideoEvent::Ready(meta(90_000)));
    shell.send_video(VideoEvent::Tracks(tracks_fixture()));
    wait_until(cx, &view, "the engine's tracks", |v| {
        v.current_video_tracks().audio.len() == 3
    });
    shell.clear_video_commands();
    right_click_picture(cx);
    let mut menu = speed_menu(cx);
    let row = menu.debug_bounds("ql-video-audio-2").expect("the AC-3 row");
    menu.simulate_click(row.center(), Modifiers::none());
    cx.run_until_parked();
    assert_eq!(
        shell.video_commands_after_start(),
        [VideoCommand::SelectAudio(2)],
        "the engine's id travels, not a list index"
    );
    // The engine has not confirmed yet: the check mark is still on track 1.
    assert_eq!(
        view.read_with(cx, |v, _| v
            .current_video_tracks()
            .audio
            .iter()
            .find(|t| t.selected)
            .map(|t| t.id)),
        Some(1),
        "no optimistic check mark"
    );
    shell.send_video(VideoEvent::Tracks(crate::shell::VideoTrackList {
        revision: 2,
        audio: tracks_fixture()
            .audio
            .into_iter()
            .map(|t| crate::shell::VideoTrack {
                selected: t.id == 2,
                ..t
            })
            .collect(),
        subtitles: tracks_fixture().subtitles,
    }));
    wait_until(cx, &view, "the engine's confirmation", |v| {
        v.current_video_tracks()
            .audio
            .iter()
            .find(|t| t.selected)
            .map(|t| t.id)
            == Some(2)
    });
}

/// "Off" is a command of its own, and a subtitle the engine refuses is a notice: playback and the
/// picture carry on.
#[gpui::test]
fn subtitles_can_be_turned_off_and_a_refused_one_is_a_notice(cx: &mut TestAppContext) {
    let _prefs = VIDEO_PREFS.lock();
    let (view, cx, shell) = playing("clip.mkv", cx);
    shell.send_video(VideoEvent::Ready(meta(90_000)));
    shell.send_video(VideoEvent::Tracks(tracks_fixture()));
    wait_until(cx, &view, "the engine's tracks", |v| {
        v.current_video_tracks().selected_subtitle().is_some()
    });
    shell.clear_video_commands();
    right_click_picture(cx);
    let mut menu = speed_menu(cx);
    let off = menu
        .debug_bounds("ql-video-subtitle-off")
        .expect("the Off row");
    menu.simulate_click(off.center(), Modifiers::none());
    cx.run_until_parked();
    assert_eq!(
        shell.video_commands_after_start(),
        [VideoCommand::SelectSubtitle(None)]
    );
    // The picture keeps playing while the engine has no subtitle selected.
    assert_eq!(
        view.read_with(cx, |v, _| video_state(v)),
        Some(VideoUiState::Playing)
    );
    shell.send_video(VideoEvent::Tracks(crate::shell::VideoTrackList {
        revision: 2,
        audio: tracks_fixture().audio,
        subtitles: tracks_fixture()
            .subtitles
            .into_iter()
            .map(|t| crate::shell::VideoTrack {
                selected: false,
                ..t
            })
            .collect(),
    }));
    wait_until(cx, &view, "subtitles off", |v| {
        v.current_video_tracks().selected_subtitle().is_none()
    });
    shell.send_video(VideoEvent::TrackError {
        subtitle: true,
        reason: "not a subtitle file".into(),
    });
    wait_until(cx, &view, "the notice", |v| {
        v.preview.as_ref().is_some_and(|p| match &p.body {
            PreviewBody::Video(view) => view.track_error.is_some(),
            _ => false,
        })
    });
    assert_eq!(
        view.read_with(cx, |v, _| video_state(v)),
        Some(VideoUiState::Playing),
        "a refused subtitle does not stop the video"
    );
}

fn picker_gate(shell: &FakeShell) -> flume::Sender<Result<Vec<PathBuf>, ShellError>> {
    let (tx, rx) = flume::bounded(1);
    assert!(shell.pick_gate.lock().replace(rx).is_none());
    tx
}

fn click_load_subtitle(
    view: &Entity<Explorer>,
    cx: &mut VisualTestContext,
    shell: &FakeShell,
    count: usize,
) {
    right_click_picture(cx);
    let mut menu = speed_menu(cx);
    let load = menu
        .debug_bounds("ql-video-subtitle-load")
        .expect("Load is visible");
    menu.simulate_click(load.center(), Modifiers::none());
    wait_until(cx, view, "the subtitle picker", |v| {
        v.video_picker_active_for_test() && shell.pick_requests.lock().len() == count
    });
}

fn pause_video(view: &Entity<Explorer>, cx: &mut VisualTestContext, shell: &FakeShell) {
    shell.send_video(VideoEvent::State {
        playing: false,
        ended: false,
        position_ms: 4_000,
    });
    wait_until(cx, view, "paused", |v| {
        video_state(v) == Some(VideoUiState::Paused)
    });
}

fn picker_notice(v: &Explorer) -> bool {
    matches!(v.preview.as_ref().map(|p| &p.body), Some(PreviewBody::Video(view)) if view.track_error.is_some())
}

fn paused_picker_completion(cx: &mut TestAppContext, fail: bool) {
    // The blur at the end of this test closes Quick Look, so it needs the setting that does.
    cx.update(|cx| {
        crate::settings::SettingsStore::global(cx).update(cx, |store, cx| {
            store.update(|st| st.keep_quick_look_on_blur = false, cx);
        });
    });
    cx.run_until_parked();
    let (view, cx, shell) = playing("clip.mkv", cx);
    shell.send_video(VideoEvent::Tracks(tracks_fixture()));
    pause_video(&view, cx, &shell);
    let gate = picker_gate(&shell);
    click_load_subtitle(&view, cx, &shell, 1);
    // The duplicate uses the production entry, not another simulated picker.
    cx.update(|window, cx| view.update(cx, |v, cx| v.load_video_subtitle_for_test(window, cx)));
    switch_away(cx);
    assert!(view.read_with(cx, |v, _| v.quick_look));
    assert_eq!(shell.stopped_videos(), 0);
    assert_eq!(shell.pick_requests.lock().len(), 1);
    shell.clear_video_commands();
    gate.send(if fail {
        Err(ShellError::Io(std::io::Error::other("picker test failure")))
    } else {
        Ok(Vec::new())
    })
    .unwrap();
    wait_until(cx, &view, "picker completion", |v| {
        v.video_controls.picker_completions == 1
    });
    assert!(shell.video_commands().is_empty());
    assert_eq!(
        view.read_with(cx, |v, _| v.current_video_tracks()),
        tracks_fixture()
    );
    assert_eq!(view.read_with(cx, |v, _| picker_notice(v)), fail);
    assert!(!view.read_with(cx, |v, _| v.video_picker_active_for_test()));
    assert!(view.read_with(cx, |v, _| v.quick_look));
    assert_eq!(
        view.read_with(cx, |v, _| video_state(v)),
        Some(VideoUiState::Paused)
    );
    if fail {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        assert!(cx.debug_bounds("ql-video-subtitle-notice").is_some());
    }
    // The exemption is gone: this later deactivation is not the dialog's own focus loss.
    switch_back(cx);
    switch_away(cx);
    assert!(!view.read_with(cx, |v, _| v.quick_look));
    assert_eq!(shell.stopped_videos(), 1);
}

#[gpui::test]
fn a_paused_video_survives_its_picker_cancellation(cx: &mut TestAppContext) {
    paused_picker_completion(cx, false);
}

#[gpui::test]
fn a_paused_video_survives_its_picker_error_with_a_notice(cx: &mut TestAppContext) {
    paused_picker_completion(cx, true);
}

fn late_picker_completion(
    cx: &mut TestAppContext,
    same_path: bool,
    result: Result<Vec<PathBuf>, ShellError>,
) {
    let (view, cx, shell) = folder(vec![file("a.mkv", 4096), file("b.mkv", 4096)], cx);
    cx.simulate_keystrokes("down space");
    wait_until(
        cx,
        &view,
        "the first player",
        Explorer::video_player_ready_for_test,
    );
    let old = picker_gate(&shell);
    click_load_subtitle(&view, cx, &shell, 1);
    if same_path {
        cx.simulate_keystrokes("space");
        assert!(!view.read_with(cx, |v, _| v.quick_look));
        cx.simulate_keystrokes("space");
    } else {
        cx.simulate_keystrokes("down");
    }
    wait_until(cx, &view, "the replacement player", |v| {
        shell.video_opens.lock().len() == 2 && v.video_player_ready_for_test()
    });
    let new = picker_gate(&shell);
    click_load_subtitle(&view, cx, &shell, 2);
    right_click_picture(cx);
    let focus = cx.update(|window, cx| window.focused(cx));
    shell.clear_video_commands();
    old.send(result).unwrap();
    wait_until(cx, &view, "the retired picker result", |v| {
        v.video_controls.picker_completions == 1
    });
    assert!(
        shell.video_commands().is_empty(),
        "no attachment to replacement media"
    );
    assert!(
        view.read_with(cx, |v, _| v.video_picker_active_for_test()),
        "new picker scope survives"
    );
    assert!(
        view.read_with(cx, |v, _| v.video_controls.menu.is_some()),
        "new menu survives"
    );
    assert!(!view.read_with(cx, |v, _| picker_notice(v)));
    assert_eq!(
        cx.update(|window, cx| window.focused(cx)),
        focus,
        "late result cannot steal focus"
    );
    new.send(Ok(Vec::new())).unwrap();
    wait_until(cx, &view, "the current picker cancellation", |v| {
        v.video_controls.picker_completions == 2
    });
    assert!(!view.read_with(cx, |v, _| v.video_picker_active_for_test()));
    assert!(view.read_with(cx, |v, _| v.video_controls.menu.is_some()));
}

#[gpui::test]
fn a_late_subtitle_cannot_attach_to_the_same_path_reopened(cx: &mut TestAppContext) {
    late_picker_completion(cx, true, Ok(vec![PathBuf::from(r"C:\clips\old.srt")]));
}

#[gpui::test]
fn a_late_subtitle_cannot_attach_to_a_different_video(cx: &mut TestAppContext) {
    late_picker_completion(cx, false, Ok(vec![PathBuf::from(r"C:\clips\old.srt")]));
}

#[gpui::test]
fn a_late_picker_cancel_cannot_clear_a_new_picker(cx: &mut TestAppContext) {
    late_picker_completion(cx, true, Ok(Vec::new()));
}

#[gpui::test]
fn a_late_picker_error_cannot_disturb_a_new_picker(cx: &mut TestAppContext) {
    late_picker_completion(
        cx,
        true,
        Err(ShellError::Io(std::io::Error::other("old failure"))),
    );
}

#[gpui::test]
fn a_current_picker_attaches_only_its_first_subtitle(cx: &mut TestAppContext) {
    let (view, cx, shell) = playing("clip.mkv", cx);
    let gate = picker_gate(&shell);
    click_load_subtitle(&view, cx, &shell, 1);
    shell.clear_video_commands();
    let subtitle = PathBuf::from(r"C:\clips\chosen.ass");
    gate.send(Ok(vec![subtitle.clone()])).unwrap();
    wait_until(cx, &view, "attachment", |v| {
        v.video_controls.picker_completions == 1
    });
    assert_eq!(
        shell.video_commands(),
        [VideoCommand::AttachSubtitle(subtitle)]
    );
    assert!(!view.read_with(cx, |v, _| v.video_picker_active_for_test()));
}

#[gpui::test]
fn releasing_the_picker_owner_releases_the_video_session(cx: &mut TestAppContext) {
    let (view, cx, shell) = playing("clip.mkv", cx);
    let gate = picker_gate(&shell);
    click_load_subtitle(&view, cx, &shell, 1);
    let weak = view.downgrade();
    cx.update(|window, _| window.remove_window());
    drop(view);
    cx.run_until_parked();
    assert!(
        weak.upgrade().is_none(),
        "the picker must not retain its tab"
    );
    // The entity's fields (and so the player's stop) drop when the app flushes the release queue.
    for _ in 0..100 {
        if shell.stopped_videos() == 1 {
            break;
        }
        cx.cx.update(|_| {});
    }
    assert_eq!(shell.stopped_videos(), 1);
    shell.clear_video_commands();
    gate.send(Ok(vec![PathBuf::from(r"C:\clips\late.srt")]))
        .unwrap();
    cx.run_until_parked();
    assert!(shell.video_commands().is_empty());
}

#[gpui::test]
fn a_reopened_host_accepts_revision_zero_but_not_old_generation_tracks(cx: &mut TestAppContext) {
    let (view, cx, shell) = playing("clip.mkv", cx);
    let mut old_tracks = tracks_fixture();
    old_tracks.revision = 50;
    shell.send_video(VideoEvent::Tracks(old_tracks.clone()));
    wait_until(cx, &view, "old revision", |v| {
        v.current_video_tracks().revision == 50
    });
    let generation = view.update(cx, |v, cx| v.reopen_video_for_test(cx));
    assert!(view.read_with(cx, |v, _| v.current_video_tracks().audio.is_empty()));
    assert!(!view.update(cx, |v, cx| v.video_event_for_test(
        generation,
        VideoEvent::Tracks(old_tracks),
        cx
    )));
    assert!(view.read_with(cx, |v, _| v.current_video_tracks().audio.is_empty()));
    wait_until(cx, &view, "the new host", |v| {
        shell.video_opens.lock().len() == 2 && v.video_player_ready_for_test()
    });
    let mut fresh = tracks_fixture();
    fresh.revision = 0;
    fresh.audio[0].name = "New host track".into();
    shell.send_video(VideoEvent::Tracks(fresh.clone()));
    wait_until(cx, &view, "revision zero", |v| {
        v.current_video_tracks() == fresh
    });
    assert!(!view.update(cx, |v, cx| v.video_event_for_test(
        generation,
        VideoEvent::Tracks(tracks_fixture()),
        cx
    )));
    assert_eq!(view.read_with(cx, |v, _| v.current_video_tracks()), fresh);
}

fn many_tracks() -> crate::shell::VideoTrackList {
    use crate::shell::{VideoTrack, VideoTrackList};
    let tracks = |start: i64| {
        (0..40)
            .map(|ix| VideoTrack {
                id: start + ix,
                name: format!("Track {ix}"),
                selected: ix == 0,
            })
            .collect()
    };
    VideoTrackList {
        revision: 1,
        audio: tracks(100),
        subtitles: tracks(200),
    }
}

#[gpui::test]
fn long_video_menus_are_bounded_scrollable_and_keyboard_reachable(cx: &mut TestAppContext) {
    let work = crate::popup::ScreenRect::new(0, 0, 1600, 500);
    crate::popup::set_test_monitors(vec![crate::popup::Monitor {
        bounds: work,
        work,
        scale: 1.,
    }]);
    let (view, cx, shell) = playing("clip.mkv", cx);
    shell.send_video(VideoEvent::Tracks(many_tracks()));
    wait_until(cx, &view, "all 80 tracks", |v| {
        v.current_video_tracks().audio.len() == 40 && v.current_video_tracks().subtitles.len() == 40
    });
    right_click_picture(cx);
    let mut menu = speed_menu(cx);
    let panel = menu.debug_bounds("ql-video-rate-menu").unwrap();
    let scroll = menu.debug_bounds("ql-video-menu-rows").unwrap();
    let off = menu.debug_bounds("ql-video-subtitle-off").unwrap();
    let load = menu.debug_bounds("ql-video-subtitle-load").unwrap();
    assert!(panel.size.height <= menu.update(|window, _| window.viewport_size().height));
    assert!(
        panel.size.height < px(500.),
        "bounded by the supplied monitor height: {panel:?}"
    );
    assert!(scroll.size.height < crate::theme::h_ctl_sm() * 86.);
    assert!(panel.contains(&off.center()) && panel.contains(&load.center()));
    assert_eq!(
        view.read_with(cx, |v, _| v.video_menu_scroll_for_test().unwrap().0),
        92
    );
    menu.simulate_event(ScrollEvent {
        position: scroll.center(),
        delta: ScrollDelta::Lines(point(0., -12.)),
        modifiers: Modifiers::none(),
        ..ScrollEvent::default()
    });
    menu.run_until_parked();
    assert!(
        view.read_with(cx, |v, _| v.video_menu_scroll_for_test().unwrap().2.y) < px(0.),
        "wheel moves the actual scroll handle"
    );
    cx.simulate_keystrokes("end up up");
    menu.update(|window, _| window.refresh());
    menu.run_until_parked();
    let (count, highlighted, offset) =
        view.read_with(cx, |v, _| v.video_menu_scroll_for_test().unwrap());
    assert_eq!((count, highlighted), (92, Some(89)));
    assert!(offset.y < px(0.));
    let last = menu.debug_bounds("ql-video-subtitle-239").unwrap();
    assert!(
        scroll.contains(&last.center()),
        "keyboard reveals last subtitle: {last:?} in {scroll:?}"
    );
    shell.clear_video_commands();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(
        shell.video_commands(),
        [VideoCommand::SelectSubtitle(Some(239))]
    );
    assert_eq!(
        view.read_with(cx, |v, _| v
            .current_video_tracks()
            .selected_subtitle()
            .map(|t| t.id)),
        Some(200),
        "checks still wait for the engine"
    );

    right_click_picture(cx);
    cx.simulate_keystrokes("home");
    for _ in 0..45 {
        cx.simulate_keystrokes("down");
    }
    let mut menu = speed_menu(cx);
    // The scroll container records its children and overflow one frame before a requested
    // item can be revealed; paint a couple of frames so the reveal is real.
    for _ in 0..3 {
        menu.update(|window, _| window.refresh());
        menu.run_until_parked();
    }
    let (count, highlighted, offset) =
        view.read_with(cx, |v, _| v.video_menu_scroll_for_test().unwrap());
    assert_eq!(count, 92);
    // Deep in the audio section (one dispatched key can land while the menu is being focused;
    // the exact count is proven above), so the highlighted row must be the one revealed.
    let Some(row_ix) = highlighted.filter(|ix| (44..=54).contains(ix)) else {
        panic!("the highlight should be deep in the audio tracks: {highlighted:?}");
    };
    assert!(
        offset.y < px(0.),
        "the list scrolled for the reveal: {offset:?}"
    );
    let audio = 100 + (row_ix - 10) as i64;
    let selector: &'static str = Box::leak(format!("ql-video-audio-{audio}").into_boxed_str());
    let rows = menu.debug_bounds("ql-video-menu-rows").unwrap();
    let row = menu.debug_bounds(selector).expect("the highlighted row");
    assert!(
        rows.contains(&row.center()),
        "highlight {row_ix} revealed: rows={rows:?} row={row:?}"
    );
    shell.clear_video_commands();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(shell.video_commands(), [VideoCommand::SelectAudio(audio)]);

    right_click_picture(cx);
    shell.clear_video_commands();
    cx.simulate_keystrokes("end up enter");
    cx.run_until_parked();
    assert_eq!(shell.video_commands(), [VideoCommand::SelectSubtitle(None)]);
    let gate = picker_gate(&shell);
    right_click_picture(cx);
    cx.simulate_keystrokes("end enter");
    wait_until(cx, &view, "keyboard Load", |v| {
        v.video_picker_active_for_test() && shell.pick_requests.lock().len() == 1
    });
    gate.send(Ok(Vec::new())).unwrap();
    wait_until(cx, &view, "keyboard Load cancelled", |v| {
        v.video_controls.picker_completions == 1
    });
}

/// The session preferences the new playback tests share: every test starts from the defaults and
/// puts them back, even when it fails.
struct PlaybackPrefs;

impl Drop for PlaybackPrefs {
    fn drop(&mut self) {
        crate::prefs::set_video_rate(1.0);
    }
}

/// `L` and loop: the end seeks to 0 and plays again, once; the repeated state reports that follow
/// an ended player send nothing more, and auto-next does not also move on.
#[gpui::test]
fn loop_restarts_the_video_once_per_end(cx: &mut TestAppContext) {
    let _prefs = VIDEO_PREFS.lock();
    let _reset = PlaybackPrefs;
    let (view, cx, shell) = playing("clip.mp4", cx);
    view.update(cx, |v, _| {
        v.video_loop = true;
        v.video_autoplay_next = true;
    });
    shell.send_video(VideoEvent::Ready(meta(90_000)));
    wait_until(cx, &view, "playing", |v| {
        video_state(v) == Some(VideoUiState::Playing)
    });
    shell.clear_video_commands();

    shell.send_video(VideoEvent::State {
        playing: false,
        ended: true,
        position_ms: 90_000,
    });
    wait_until(cx, &view, "looping", |v| {
        video_state(v) == Some(VideoUiState::Playing) && video_position(v) == Some(0)
    });
    assert_eq!(
        shell.video_commands(),
        [VideoCommand::Seek(0), VideoCommand::Play],
        "one restart, not a move to the next video"
    );
    assert_eq!(
        shell.video_opens.lock().len(),
        1,
        "loop wins over auto-next"
    );

    // The player keeps reporting the end while it is still restarting: no second seek.
    shell.clear_video_commands();
    shell.send_video(VideoEvent::State {
        playing: false,
        ended: true,
        position_ms: 90_000,
    });
    cx.run_until_parked();
    assert!(shell.video_commands().is_empty());
    assert_eq!(
        view.read_with(cx, |v, _| video_state(v)),
        Some(VideoUiState::Playing)
    );
}

/// Auto-next opens the next playable video, skipping text and folders, and stops at the last one.
#[gpui::test]
fn auto_next_opens_the_next_video_and_skips_the_rest(cx: &mut TestAppContext) {
    let _prefs = VIDEO_PREFS.lock();
    let _reset = PlaybackPrefs;
    let (view, cx, shell) = folder(
        vec![
            file("a_one.mp4", 4096),
            file("b_notes.txt", 5),
            file("c_two.mp4", 4096),
            file("d_three.mp4", 4096),
        ],
        cx,
    );
    cx.simulate_keystrokes("down space");
    wait_until(cx, &view, "the first player", |v| {
        v.video_player_ready_for_test() && video_state(v).is_some()
    });
    view.update(cx, |v, _| v.video_autoplay_next = true);
    shell.send_video(VideoEvent::Ready(meta(60_000)));
    wait_until(cx, &view, "playing", |v| {
        video_state(v) == Some(VideoUiState::Playing)
    });

    shell.send_video(VideoEvent::State {
        playing: false,
        ended: true,
        position_ms: 60_000,
    });
    wait_until(cx, &view, "the second player", |_| {
        shell.video_opens.lock().len() == 2
    });
    wait_until(cx, &view, "the second player runs", |v| {
        v.video_player_ready_for_test() && video_state(v).is_some()
    });
    assert_eq!(
        shell.video_opens.lock()[1].0,
        PathBuf::from(r"C:\clips\c_two.mp4"),
        "the text file is skipped"
    );

    shell.send_video(VideoEvent::Ready(meta(60_000)));
    wait_until(cx, &view, "the second video plays", |v| {
        video_state(v) == Some(VideoUiState::Playing)
    });
    shell.send_video(VideoEvent::State {
        playing: false,
        ended: true,
        position_ms: 60_000,
    });
    wait_until(cx, &view, "the third player", |_| {
        shell.video_opens.lock().len() == 3
    });
    wait_until(cx, &view, "the third player runs", |v| {
        v.video_player_ready_for_test() && video_state(v).is_some()
    });
    assert_eq!(
        shell.video_opens.lock()[2].0,
        PathBuf::from(r"C:\clips\d_three.mp4")
    );

    shell.send_video(VideoEvent::Ready(meta(60_000)));
    wait_until(cx, &view, "the last video plays", |v| {
        video_state(v) == Some(VideoUiState::Playing)
    });
    shell.send_video(VideoEvent::State {
        playing: false,
        ended: true,
        position_ms: 60_000,
    });
    wait_until(cx, &view, "the last video ends", |v| {
        video_state(v) == Some(VideoUiState::Ended)
    });
    cx.run_until_parked();
    assert_eq!(shell.video_opens.lock().len(), 3, "nowhere left to go");
}

/// `.` and `,` step one frame: the forward key pauses first and asks the engine for its next
/// frame; the backward key seeks one frame's duration. The bar follows both.
#[gpui::test]
fn frame_keys_step_one_frame_at_a_time(cx: &mut TestAppContext) {
    let _prefs = VIDEO_PREFS.lock();
    let _reset = PlaybackPrefs;
    let (view, cx, shell) = playing("clip.mp4", cx);
    shell.send_video(VideoEvent::Ready(meta(10_000)));
    wait_until(cx, &view, "playing", |v| {
        video_state(v) == Some(VideoUiState::Playing)
    });
    shell.send_video(VideoEvent::State {
        playing: true,
        ended: false,
        position_ms: 5_000,
    });
    wait_until(cx, &view, "where it is", |v| {
        video_position(v) == Some(5_000)
    });
    shell.clear_video_commands();

    cx.simulate_keystrokes(".");
    assert_eq!(
        shell.video_commands(),
        [VideoCommand::Pause, VideoCommand::NextFrame],
        "pause, then the engine's next frame"
    );
    assert_eq!(
        view.read_with(cx, |v, _| (video_state(v), video_position(v))),
        (Some(VideoUiState::Paused), Some(5_033))
    );

    // Already paused: no second pause, just the next frame.
    shell.clear_video_commands();
    cx.simulate_keystrokes(".");
    assert_eq!(shell.video_commands(), [VideoCommand::NextFrame]);
    assert_eq!(view.read_with(cx, |v, _| video_position(v)), Some(5_066));

    shell.clear_video_commands();
    cx.simulate_keystrokes(",");
    assert_eq!(
        shell.video_commands(),
        [VideoCommand::Seek(5_033)],
        "back one frame's duration"
    );
    assert_eq!(
        view.read_with(cx, |v, _| (video_state(v), video_position(v))),
        (Some(VideoUiState::Paused), Some(5_033))
    );

    // At the first frame the backward step stays at 0, and still shows that frame.
    view.update(cx, |v, _| {
        v.video_seek_ask.set(None);
        if let Some(PreviewBody::Video(view)) = v.preview.as_mut().map(|p| &mut p.body) {
            view.position_ms = 0;
        }
    });
    shell.clear_video_commands();
    cx.simulate_keystrokes(",");
    assert_eq!(shell.video_commands(), [VideoCommand::Seek(0)]);
    assert_eq!(view.read_with(cx, |v, _| video_position(v)), Some(0));
}

/// `[` and `]` walk the presets; the ends stop rather than wrap; the chip still waits for the
/// engine, while the next key steps from the speed last chosen.
#[gpui::test]
fn speed_keys_step_the_presets_and_stop_at_the_ends(cx: &mut TestAppContext) {
    let _prefs = VIDEO_PREFS.lock();
    let _reset = PlaybackPrefs;
    crate::prefs::set_video_rate(1.0);
    let (view, cx, shell) = playing("clip.mp4", cx);
    shell.send_video(VideoEvent::Ready(meta(60_000)));
    wait_until(cx, &view, "playing", |v| {
        video_state(v) == Some(VideoUiState::Playing)
    });
    shell.clear_video_commands();

    cx.simulate_keystrokes("] ]");
    assert_eq!(
        shell.video_commands(),
        [VideoCommand::SetRate(1.25), VideoCommand::SetRate(1.5)],
        "each key steps from the speed before it"
    );
    assert!((crate::prefs::video_rate() - 1.5).abs() < 0.005);
    assert_eq!(
        view.read_with(cx, |v, _| v.video_rate_chip_text_for_test()),
        speed_text(1.0),
        "the chip follows the engine's report, not the keys"
    );
    shell.send_video(VideoEvent::Rate(1.5));
    wait_until(cx, &view, "the chip", |v| {
        v.video_rate_chip_text_for_test() == speed_text(1.5)
    });

    shell.clear_video_commands();
    cx.simulate_keystrokes("] ] ]");
    assert_eq!(
        shell.video_commands(),
        [VideoCommand::SetRate(1.75), VideoCommand::SetRate(2.0),],
        "2 is the fastest preset"
    );
    shell.clear_video_commands();
    cx.simulate_keystrokes("]");
    assert!(shell.video_commands().is_empty(), "no wrap past the top");

    crate::prefs::set_video_rate(0.25);
    shell.clear_video_commands();
    cx.simulate_keystrokes("[");
    assert!(shell.video_commands().is_empty(), "no wrap past the bottom");
}

/// The menu's first two rows are the loop and auto-next toggles, each with its own window row.
#[gpui::test]
fn the_video_menu_toggles_loop_and_auto_next(cx: &mut TestAppContext) {
    let _prefs = VIDEO_PREFS.lock();
    let _reset = PlaybackPrefs;
    let (view, cx, shell) = playing("clip.mp4", cx);
    shell.send_video(VideoEvent::Ready(meta(60_000)));
    wait_until(cx, &view, "playing", |v| {
        video_state(v) == Some(VideoUiState::Playing)
    });

    right_click_picture(cx);
    let mut menu = speed_menu(cx);
    let loop_row = menu.debug_bounds("ql-video-loop").expect("a loop row");
    assert!(
        menu.debug_bounds("ql-video-auto-next").is_some(),
        "an auto-next row"
    );
    assert!(
        !view.read_with(cx, |v, _| v.video_loop)
            && !view.read_with(cx, |v, _| v.video_autoplay_next)
    );
    menu.simulate_click(loop_row.center(), Modifiers::none());
    cx.run_until_parked();
    assert!(
        view.read_with(cx, |v, _| v.video_loop),
        "the loop row turns it on"
    );
    assert!(
        view.update(cx, |v, _| v.video_rate_menu_rows_for_test())
            .is_none(),
        "choosing closes the menu"
    );

    right_click_picture(cx);
    let mut menu = speed_menu(cx);
    let auto_row = menu.debug_bounds("ql-video-auto-next").expect("the row");
    menu.simulate_click(auto_row.center(), Modifiers::none());
    cx.run_until_parked();
    assert!(
        view.read_with(cx, |v, _| v.video_autoplay_next),
        "the auto-next row turns it on"
    );

    // `L` is the keyboard's loop toggle.
    view.update(cx, |v, _| v.video_loop = false);
    cx.simulate_keystrokes("l");
    assert!(view.read_with(cx, |v, _| v.video_loop));
    cx.simulate_keystrokes("l");
    assert!(!view.read_with(cx, |v, _| v.video_loop));
}
