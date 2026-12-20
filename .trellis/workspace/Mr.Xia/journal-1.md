# Journal - Mr.Xia (Part 1)

> AI development session journal
> Started: 2026-11-30

---



## Session 1: Quick Look video preview
<!-- trellis-session: v=2 fp=3c295d4380e8b291 -->

**Date**: 2026-12-01
**Task**: Quick Look video preview
**Package**: arke-core
**Branch**: `main`

### Summary

Built in-app video playback for Space Quick Look: out-of-process Media Foundation host (arke.exe --video-host) with JSON control protocol and shared-memory frame ring mirroring thumb_host; Shell::open_video_player background-thread contract; Explorer::sync_video_session generation-guarded lifecycle with poster->live frame handoff and drop_image_later cleanup; deferred-seek slider_with_release; P/K play-pause, M mute, arrow-key seek; session-scoped video prefs; FakeVideoPlayer + 12 GPUI tests + 9 video_host tests; clippy clean; spec media-hosts.md.

### Git Commits

| Hash | Message |
|------|---------|
| `7b71238` | feat: play videos in Quick Look |

### Status

[OK] **Completed**


## Session 2: Customizable empty-space double-click action
<!-- trellis-session: v=2 fp=4f17f26e3c0788f3 -->

**Date**: 2026-12-01
**Task**: Customizable empty-space double-click action
**Package**: arke-core
**Branch**: `main`

### Summary

Replaced the double_click_up boolean with an EmptyDoubleClickAction enum (8 actions; None default, serde other last) wired through parse_settings_with and parse_export migrates; Settings dropdown card + 10 locale keys x7 languages; guarded dispatch in Explorer::handle_empty_double_click with parent-column row_pressed fix and open_terminal pub(super); 3 settings unit tests + 6 GPUI tests (FakeShell terminal recording); full suite 1635 passed (12 known env/order-dependent failures); clippy/fmt clean; spec settings-json.md added; changeset empty-space-double-click

### Git Commits

| Hash | Message |
|------|---------|
| `ce1cb5d` | feat: customize the empty-space double-click action |

### Status

[OK] **Completed**


## Session 3: Prefer Everything for PC-wide search (0.16.0)
<!-- trellis-session: v=2 fp=d83f190212752faa -->

**Date**: 2026-12-02
**Task**: Prefer Everything for PC-wide search (0.16.0)
**Package**: arke-core
**Branch**: `main`

### Summary

Everything (voidtools) as the whole-PC search backend for Scope::Computer: native WM_COPYDATA IPC2 client (1.4 + 1.5a window/service detection, message-pump reply wait, silent -startup launch without UAC, 60s launch cooldown, UIPI treated as IPC failure); EverythingState machine in GlobalSearch with revision-driven Explorer re-query and seamless builtin fallback; Arke query translation + authoritative Rust post-filter (exclusions, skipped drives, skip-build dirs, hidden) + rank::merge/frecent reranking + network merge; search_use_everything setting (default on) bypassing the global_search gate with Settings > Search toggle and Everything-aware gating of index controls and settings cards; 4 status keys x7 locales; FakeEverything test backend plus global_search and Explorer-level GPUI tests; live check showed Everything 1.4 rejects FILETIME-number dm: bounds, so dates translate to local ISO8601; spec arke-app/backend/everything-search.md added; released 0.16.0 (changeset, changelogs x3, Cargo.lock) and built dist/arke-0.16.0-setup.exe. Validation: app suite 1732 passed / 12 known env-order failures (pass individually), core 552 / 3 known env failures, clippy only pre-existing tests_tabs too_many_lines, fmt clean.

### Git Commits

| Hash | Message |
|------|---------|
| `fba6895` | feat: search this PC with Everything's index when it is installed |
| `c8df998` | chore(release): 0.16.0 |

### Status

[OK] **Completed**


## Session 4: 整机搜索标签页（computer search tab）
<!-- trellis-session: v=2 fp=3596fd69d95f291e -->

**Date**: 2026-12-02
**Task**: 整机搜索标签页（computer search tab）
**Package**: arke-core
**Branch**: `main`

### Summary

Whole-PC scope now opens a dedicated, reusable 整机搜索 tab (search icon, typed text carried, origin pane back to its folder); Explorer computer_page flag + ExplorerEvent::ComputerSearch, request_scope vs set_scope split, panel scope-row removal with keyboard entry fix, Esc clears in place (serial invalidated), folder results leave the page, path bar follows the highlighted result (full path piece), singleton reuse per window, CLI --search routes there, cross-window moves carry the query and are refused when the destination already has a search page; 9 workspace tests + 4 move tests + updated existing tests; spec everything-search.md extended; released 0.17.0 (changeset, changelogs x3), installer built via Inno Setup 7 local, tag v0.17.0 pushed. Validation: app suite 1745 passed / 12 known env failures, clippy/fmt clean.

### Git Commits

| Hash | Message |
|------|---------|
| `6cc5a8b` | feat: search the whole PC in a dedicated, reusable search tab |
| `1a410b0` | chore(release): 0.17.0 |

### Status

[OK] **Completed**


## Session 5: Custom terminal program for Open in Terminal
<!-- trellis-session: v=2 fp=5eeaed06f85bb5c6 -->

**Date**: 2026-12-03
**Task**: Custom terminal program for Open in Terminal
**Package**: arke-core
**Branch**: `main`

### Summary

Open in Terminal (empty-space double-click action, explorer menu, sidebar menu) can launch a terminal program named in Settings > Files (terminal_program, {dir} placeholder), reusing the external.rs command-template machinery (Use::Terminal, Piece::Dir, open_terminal_at); empty keeps the Windows Terminal -> PowerShell default, remote paths keep the shell's refusal, an unusable setting shows error.terminal_failed with no silent fallback. Verified real Pebrel behavior locally (pebrel.exe <dir> opens a new window at the directory). Settings field + 7 locales; external 19 / settings 33 / terminal 11 tests green (new UI + integration tests), locale/theme guards green; full suite 1751 passed with the 12 known env-only failures; clippy clean except the pre-existing tests_tabs.rs too_many_lines. Released 0.18.0 (changeset, changelogs x3), installer built via Inno Setup 7 local (dist/arke-0.18.0-setup.exe), tag v0.18.0 pushed.

### Git Commits

| Hash | Message |
|------|---------|
| `8aad13f` | feat: Open in Terminal can use a terminal program named in Settings |
| `f366280` | chore(release): 0.18.0 |

### Status

[OK] **Completed**


## Session 6: Reuse the window already showing an opened folder
<!-- trellis-session: v=2 fp=257bc6647fad59ed -->

**Date**: 2026-12-03
**Task**: Reuse the window already showing an opened folder
**Package**: arke-core
**Branch**: `main`

### Summary

Outside folder opens now dedupe globally in open_target_in (focus_folder_showing + Workspace::focus_external): a folder any window shows comes forward with its tab/side (restored when minimized), flashing when already in front; takeover marks still merge once, --new-window/--bench/API/in-app actions bypass. New folder-open-routing spec; 3 new + 2 updated tests_windows tests; minor changeset.

### Git Commits

| Hash | Message |
|------|---------|
| `9d9ad75` | feat: an opened folder comes forward instead of opening again |

### Status

[OK] **Completed**

## Session 7: Quick Look 竖屏视频适配
<!-- trellis-session: v=2 fp=2002a286c12819bf -->

**Date**: 2026-12-06
**Task**: Quick Look 竖屏视频适配 (12-06-quick-look-portrait-video)
**Package**: arke-app
**Branch**: `main`

### Summary

Quick Look on a portrait video now gets a tall card (as tall as the plain one, the picture's width plus room, floored at the key hints' 640 so the controls fit) with the controls in a strip under the picture instead of over it; landscape videos, pictures and PDFs keep the plain card byte for byte. The shared frame slot's limit is an area (1920x1080 pixels, each side <= 1920) rather than a box, so a 1080x1920 frame passes at full size instead of being shrunk to 608x1080; the player is opened with the stage's long side on both axes since the orientation isn't known when it starts, and fit_size never upscales and always returns a size that fits (exhaustive grid test). Card size switches on the frame after Ready with no animation (design decision D1). Spec media-hosts.md updated with the area-limit contract and the card-shape convention. 3 new video_host tests + 1 zoom_tests + 3 GPUI preview_video tests; in-scope suite 38/38 serial x3; fmt clean; clippy clean on touched files. Full-suite ~50 flaky failures and the tests_tabs.rs:3878 too_many_lines clippy error are pre-existing on main (verified by stash). Sub-agent dispatch was unavailable this session (pi runtime missing undici), so implement/check ran inline. Patch changeset recorded, not yet released.

### Git Commits

| Hash | Message |
|------|---------|
| `ecc8ea4` | fix(preview): Quick Look shapes its card for a portrait video |
| `f2d1030` | chore(task): archive 12-06-quick-look-portrait-video |

### Status

[OK] **Completed**

## Session 8: Quick Look 记住视频播放位置
<!-- trellis-session: v=2 fp=572c078f99357382 -->

**Date**: 2026-12-06
**Task**: Quick Look 记住视频播放位置 (12-06-quick-look-resume-position)
**Package**: arke-app
**Branch**: `main`

### Summary

Quick Look now resumes a video where it stopped: per absolute path (case-folded, not server paths) in %APPDATA%\Arke\video_positions.json, mirroring search_history.rs (Global entity, background load/save, 2 s coalesce, FILE_VERSION, atomic replace_file, `loaded` guard, not in the settings export), 500-item LRU. A stop under 3 s, at >=95% of the length, or Ended removes the entry instead of writing one. The player is opened with autoplay: false (MF fires LOADEDMETADATA on Load regardless, so Ready still comes) and the UI answers Ready with Seek(p)+Play or Play, clamping p against the real duration. Two bugs caught by the tests: StoredFile::default() carried version 0 so a saved file could not be parsed back (fixed with a manual Default carrying FILE_VERSION); and set_preview takes the preview before sync_video_session runs, so the stop was read too late when stepping down a list — fixed with remember_video_stop() called from set_preview's top and stop_video_session, keyed on video_session.path so the next item's state is never taken for the one that stopped. FakeShell gained clear_video_commands()/video_commands_after_start() since the Ready answer now logs a Play. 5 module tests + 5 GPUI tests (incl. a spot past the end of a shorter file); in-scope 47/47 serial x3; fmt clean; clippy clean on touched files (pre-existing tests_tabs.rs:3878 only). Sub-agent dispatch still unavailable (pi runtime missing undici) — inline. Minor changeset recorded, not released.

### Git Commits

| Hash | Message |
|------|---------|
| `8d5c4de` | feat(preview): Quick Look resumes a video where it stopped |
| `7e51cfa` | chore(task): archive 12-06-quick-look-resume-position |

### Status

[OK] **Completed**

## Session 9: Quick Look 视频控制条：自动淡出、可拖动、半透明
<!-- trellis-session: v=2 fp=039b3e4a4dc15f5d -->

**Date**: 2026-12-06
**Task**: Quick Look 视频控制条 (12-06-quick-look-video-controls-overlay)
**Package**: arke-app
**Branch**: `main`

### Summary

The video controls bar no longer covers a landscape video's subtitles. ControlsState has three states (Visible, Hiding, Hidden): the card's on_hover(false) starts a 1.5 s CONTROLS_LINGER task unless controls_are_busy (paused, a slider or the bar held); it goes Hiding (motion::FAST fade, straight to Hidden when motion is off) and hover(true) or touch_controls (any video key, slider release) brings it back at once, restarting the linger if the pointer is off the card; Hidden draws nothing so the click reaches the picture. The bar is placed absolutely by controls_placement(stage, fixed video_controls_size(), at) with `at` a share of the room the bar has, from ControlsState.dragged or Settings.video_controls_pos (permille, None = bottom center); drag by the bar's empty space (sliders/buttons stop_propagation first), saved on release, double click resets; pill_on(.., alpha(overlay(), 0.92)) so a little picture shows through; portrait cards opt out (strip under the picture). Key finding: an element's on_mouse_move only fires while hovered on it, so the drag's move/up live on the stage (controls_drag_on_stage) like pdf_look's pan, not on the small bar. Test-layer findings: slider.rs clears a drag on any move with no button held (so the "hold keeps them" test must really press the seek bar), simulate_click hardcodes click_count 1 (double click via simulate_event), and a pointer 1 px inside the stage edge may hit nothing. 9 new GPUI tests + 1 settings round-trip; in-scope 90/90 serial x3; fmt clean; clippy clean on touched files (pre-existing tests_tabs.rs:3878 only). Inline (sub-agent dispatch still broken in this pi install). Minor changeset recorded, not released.

### Git Commits

| Hash | Message |
|------|---------|
| `d713d30` | feat(preview): Quick Look's video controls fade, drag aside, let through |
| `0c3eeae` | chore(task): archive 12-06-quick-look-video-controls-overlay |

### Status

[OK] **Completed**


## Session 10: Quick Look 视频倍速播放
<!-- trellis-session: v=2 fp=6acddc4f7e8b21fc -->

**Date**: 2026-12-07
**Task**: Quick Look 视频倍速播放
**Package**: arke-app
**Branch**: `main`

### Summary

Quick Look's videos play at 0.5x-2x: a right-click on the picture or the speed chip opens a six-speed menu with the playing speed checked. The rate is session-scoped like volume/mute and carried to the next video; the engine's Rate report is the only source for the chip and the menu, and a speed chosen while the host is still opening is re-sent before the first Play. Two fixes found by tests: the host re-asks for the remembered speed on PLAYING when MF reports 1x spuriously, and Ready answers Seek/Play under the remembered rate.

### Main Changes

- Right-click or the speed chip opens the 0.5x-2x menu; the chip always shows the current speed
- The chosen rate survives to the next video and is applied before playback starts

### Git Commits

| Hash | Message |
|------|---------|
| `c3e8f16` | feat(preview): Quick Look's video speed, and the volume over the speaker |
| `c9f352c` | chore(task): archive 12-06-quick-look-video-speed |

### Testing

- [OK] preview_video 46/46 serial after both Quick Look features; full app 1827 passed with only the known environment failures

### Status

[OK] **Completed**


## Session 11: Quick Look 音量垂直浮层
<!-- trellis-session: v=2 fp=bac08460de1922fe -->

**Date**: 2026-12-07
**Task**: Quick Look 音量垂直浮层
**Package**: arke-app
**Branch**: `main`

### Summary

The video controls bar loses its 72 px sideways volume slider: the speaker opens a narrow vertical panel above it (below it when the bar is dragged too near the stage's top and the card would clip it), after 120 ms of hover; leaving both closes it after 250 ms, a held slider never does, and the closing ghost is inert. Volume grows upward (0 at the bottom), clicking the track jumps, the wheel turns 5% a notch, and the speaker's waves follow the volume (two, one, none) with the crossed icon only for silence. Clicking the speaker or M mutes and remembers the last audible volume (5% floor, 50% default); a click from a mute or from 0 restores it. Session-only in prefs; new vertical slider in slider.rs; spec media-hosts.md updated. 6 new GPUI tests plus the updated M test; in-scope 46/46 serial; fmt clean; clippy only the pre-existing tests_tabs baseline.

### Main Changes

- Volume is a vertical panel over the speaker; the controls bar is 72 px narrower
- Hover opens after 120 ms, leaving closes after 250 ms, a drag keeps it, the wheel is 5% a notch
- Icon states follow the volume; mute or 0 restores the last audible volume

### Git Commits

| Hash | Message |
|------|---------|
| `c3e8f16` | feat(preview): Quick Look's video speed, and the volume over the speaker |
| `de770a9` | chore(task): archive 12-07-quick-look-volume-popover |

### Testing

- [OK] 6 new volume tests (open/close geometry, drag keeps, mute/restore, drag to 0, wheel, flip at the stage top); preview_video 46/46; full app 1827 passed, 12 known environment failures (2 fail alone too: locale sort, DNS)

### Status

[OK] **Completed**


## Session 12: Quick Look 剧场与全屏模式
<!-- trellis-session: v=2 fp=627d3620f05b47a1 -->

**Date**: 2026-12-07
**Task**: Quick Look 剧场与全屏模式
**Package**: arke-app
**Branch**: `main`

### Summary

Quick Look's video card gains two bigger presentation modes. LookMode (Normal/Theater/Fullscreen{from_theater}) is a preview-wide state: theater draws the card as the whole viewport (square corners, no key-hint strip, title bar kept) and look_area uses look_stage_fill; fullscreen toggles the real OS window (Window::toggle_fullscreen) and comes back to the mode it started from. Entries: ql-video-theater/ql-video-fullscreen buttons whose icons and tooltips flip with the mode, T/F picture keys, F11 through the new ToggleLookFullscreen action, and a double click on the picture. The single click on the picture now waits PICTURE_CLICK_DELAY (300 ms) before playing or pausing; a fast double click cancels it, a slow one past the delay gets the first click taken back before the theater switches. Esc unwinds fullscreen, then theater, then closes Quick Look (after the rate menu). Closing Quick Look while fullscreen keeps the ghost full-bleed and leaves the window after the fade via look_exit_pending in before_render (close paths may have no window); all toggles check window.is_fullscreen so they never double-toggle, and a fullscreen left behind by another tab's preview can be left with Esc or F11. 4 new SVG icons and 4 locale keys x 7 languages; media-hosts.md updated. Test-platform note: on_next_frame callbacks never fire in tests, so the fullscreen exit is a direct toggle in before_render. 7 new GPUI tests; preview_video 53/53; full app 1834 passed with only the 12 known environment failures; fmt clean; clippy only the tests_tabs baseline.

### Main Changes

- Theater mode fills the window (title bar kept) and fullscreen toggles the real OS window
- T/F/F11, two bar buttons and a double click on the picture reach the modes; Esc unwinds them in order

### Git Commits

| Hash | Message |
|------|---------|
| `1229aa9` | feat(preview): Quick Look's videos get theater and fullscreen modes |
| `c4f5db0` | chore(task): archive 12-07-quick-look-video-theater-fullscreen |

### Testing

- [OK] preview_video 53/53 serial (7 new); full app 1834 passed, 12 known environment failures; fmt clean; clippy baseline only

### Status

[OK] **Completed**


## Session 13: Quick Look 剧场模式拖动窗口
<!-- trellis-session: v=2 fp=b61c7be640ac0418 -->

**Date**: 2026-12-08
**Task**: Quick Look 剧场模式拖动窗口
**Package**: arke-app
**Branch**: `main`

### Summary

Quick Look's theater mode moves the window by dragging its title bar. The header's title part (kind icon and the name over its details line) becomes a WindowControlArea::Drag caption area in LookMode::Theater only, the same mechanism as explorer_topbar::title_drag; the action buttons stay outside it as siblings so their clicks are never taken, and a double click maximises/restores. Normal mode and fullscreen keep client-only headers. The header was split into quick_look_header + quick_look_title to stay under clippy's line budget; a debug selector flips ql-header-drag/ql-header-static with the mode. media-hosts.md updated; changeset added. 1 new GPUI test (area only in theater, full-bar height, ends before Open, a press leaves Quick Look open, fullscreen has none); preview_video 72/72, quick_look 19/19; the new test 3x; fmt clean; clippy no new warnings on touched files.

### Main Changes

- In theater the header's title part drags the window (WindowControlArea::Drag); a double click maximizes/restores
- Buttons stay outside the drag area; normal mode and fullscreen keep client-only headers

### Git Commits

| Hash | Message |
|------|---------|
| `d6e9df5` | feat(preview): Quick Look's theater title bar drags the window |
| `3b2279a` | chore(task): archive 12-08-quick-look-theater-window-drag |

### Testing

- [OK] [OK] preview_video 72/72 serial; quick_look 19/19; theater_header_drags_the_window 3x; fmt clean; clippy only pre-existing warnings; OS-level drag needs a native check

### Status

[OK] **Completed**


## Session 14: Quick Look 底部按键提示可点击
<!-- trellis-session: v=2 fp=986ac5f052850cb0 -->

**Date**: 2026-12-08
**Task**: Quick Look 底部按键提示可点击
**Package**: arke-app
**Branch**: `main`

### Summary

Quick Look's footer key hints became clickable buttons, one per direction (user chose the split model): up previous, down next, P/K play-pause, left/right seek 5 s (video) or turn pages, Enter open, Esc close. A click calls the same function its key calls (look_step, look_open, close_quick_look, toggle_video_playback, seek_quick_look_video(SEEK_STEP_MS), turn_pdf_page), never a synthetic key, so guards are shared: previous at the first item and next at the last are dimmed and have no listener. The row is fitted by measuring label widths through top_bar::text_width: the base four are drawn at look_hints_min_w() and only while they fit beside the position and its step buttons, the preview's own hints (play, seek, pages) follow in order only while they still fit, and nothing is drawn rather than clipped. Locale keys: four new (ql_hint_prev/next/seek_back/seek_forward) in seven languages, obsolete ql_key_move/ql_key_pages/ql_key_seek removed; SEEK_STEP_MS hoisted so explorer.rs's left/right use it too. media-hosts.md updated with the hint contract; minor changeset. 5 new GPUI tests (step/open, close, video play and ±5 s seek, PDF pages, fit at minimum width and no row below it).

### Main Changes

- Footer hints are buttons, one per direction, with ql-hint-* ids; clicks reuse the keys' own functions
- Fit by measurement: base four plus preview hints only while they fit, never clipped
- New hint locales in seven languages, obsolete ql_key_* keys removed, SEEK_STEP_MS shared

### Git Commits

| Hash | Message |
|------|---------|
| `6506953` | feat(preview): make Quick Look's key hints clickable |
| `44be08f` | chore(task): archive 12-08-quick-look-clickable-hints |

### Testing

- [OK] [OK] quick_look 23/23; preview_video 74/74; ui_text_comes_from_locales, ui_code_uses_theme_tokens, every_control_is_named pass; fmt clean; clippy no new warnings on touched files; full app has 57 environment/concurrency failures that pass in isolation or per partition

### Status

[OK] **Completed**


## Session 15: Quick Look 横屏视频卡片贴合画面
<!-- trellis-session: v=2 fp=21d4bfbff211ce5f -->

**Date**: 2026-12-09
**Task**: Quick Look 横屏视频卡片贴合画面
**Package**: arke-app
**Branch**: `main`

### Summary

Quick Look 的卡片在横屏/方形视频尺寸上报后也按画面比例收紧：画面仍完整 Contain，仅去掉 stage 多余背景；竖屏、剧场与全屏不变。

### Main Changes

- look_card_for 新增横屏/方形分支：fit_rect 在普通 stage 内取画面，再加回 h_bar/h_ctx/2px
- 新增 video_fit；portrait_fit 保留给竖屏条带布局
- look_area 使用 look_stage_for(fit)，浮动控制条与后续帧盒使用实际绘制区域
- 更新卡片单元测试与横屏 UI 用例，新增 4:3/21:9/1:1 断言

### Git Commits

| Hash | Message |
|------|---------|
| `6cfe25d` | feat(preview): fit Quick Look's card to landscape and square videos |
| `77485ef` | chore(task): archive 12-09-quick-look-landscape-card-fit |

### Testing

- [OK] cargo test -p arke-app --bin arke preview_video:: (74 passed)
- [OK] cargo test -p arke-app --bin arke quick_look -- --test-threads=1 (23 passed)
- [OK] cargo test -p arke-app --bin arke zoom_tests (5 passed)
- [OK] cargo fmt --check

### Status

[OK] **Completed**


## Session 16: 多选图片合并为一份 PDF
<!-- trellis-session: v=2 fp=6e0e5eecb2cb0c98 -->

**Date**: 2026-12-09
**Task**: 多选图片合并为一份 PDF
**Package**: arke-core
**Branch**: `main`

### Summary

新增多选图片右键合并为一份 PDF：每张图片一页 A4，按 EXIF 方向转正，横向图片使用横向 A4；baseline 8-bit JPEG 以 DCTDecode 原字节嵌入，其余格式解码后透明铺白。PDF 逐页流式写入 .pdf.partial，成功后原子改名，取消或失败不留文件，同名自动编号，完成后选中并进入改名。12 个核心测试与 8 个应用测试通过。

### Git Commits

| Hash | Message |
|------|---------|
| `096fd29` | feat(explorer): merge selected images into one PDF |

### Status

[OK] **Completed**


## Session 17: 修复合并 PDF 的页面镜像
<!-- trellis-session: v=2 fp=bb1618b0aab8cbd7 -->

**Date**: 2026-12-09
**Task**: 修复合并 PDF 的页面镜像
**Package**: arke-core
**Branch**: `main`

### Summary

合并生成 PDF 的页面矩阵按 y 向下书写，而 PDF 图像空间 y 向上，导致每页上下镜像、EXIF 5–8 还差四分之一转。placement() 改为 y-up 矩阵（正立时 d=+drawn_h），旧的出框测试换成与 DynamicImage::apply_orientation 逐角比对，并补页内居中测试。

### Main Changes

- placement() 改为 y-up 矩阵，页面不再镜像，EXIF 5–8 的转向归位
- 四角测试改为对照 apply_orientation；新增 a_page_is_centred_in_its_margins
- spec pdf-merge.md 记录 y-up 规则与错误矩阵，changeset 记 patch

### Git Commits

| Hash | Message |
|------|---------|
| `61669d7` | fix(core): merged PDFs mirror their pages, whose matrix ran y-down |
| `ba24e5f` | chore(task): archive 12-09-fix-pdf-merge-orientation |

### Testing

- [OK] cargo test -p arke-core pdf_merge (13 passed)
- [OK] cargo test -p arke-app merge_pdf (8 passed)
- [OK] cargo test -p arke-core: 600 passed, 3 环境相关失败 (net/sort/format)
- [OK] cargo clippy -p arke-core --tests: 无新增告警

### Status

[OK] **Completed**


## Session 18: Quick Look 图片与 PDF 旋转
<!-- trellis-session: v=2 fp=ecfc18fdbc7a4905 -->

**Date**: 2026-12-09
**Task**: Quick Look 图片与 PDF 旋转
**Package**: arke-core
**Branch**: `feat/quick-look-rotate`

### Summary

空格预览中的图片和 PDF 可每次旋转 90 度（Ctrl+Shift++ / Ctrl+Shift+-），保留 Ctrl++/-/0 缩放；旋转仅改视图，PDF 翻页保持角度，底栏提供可点击的 ↻/↺ 提示。补上 PDF 自带 /Rotate 的文本角度换算。

### Git Commits

| Hash | Message |
|------|---------|
| `84f6afb` | feat(explorer): turn Quick Look PDFs and images a quarter turn |

### Status

[OK] **Completed**


## Session 19: 修复快速预览旋转快捷键
<!-- trellis-session: v=2 fp=ee731c3e558b5ed2 -->

**Date**: 2026-12-09
**Task**: 修复快速预览旋转快捷键
**Package**: arke-app
**Branch**: `main`

### Summary

快速预览里 Ctrl+Shift+= / Ctrl+Shift+- 在 Windows 上一直没反应：KeyBinding::new 绕过了平台键盘映射，而 Windows 会把 Shift+= 报成 Ctrl + '+'（Shift+- 报成 '_'）并丢掉 Shift。改为与视图快捷键同走 KeyBinding::load，上下文仍是 FileList，显示键位不变；补了 key-bindings.md 规范和 patch changeset。

### Main Changes

- 旋转键改走 KeyBinding::load，Ctrl+Shift+= / Ctrl+Shift+- 恢复；缩放键与旋转逻辑未动
- 新增 spec key-bindings.md：new vs load、测试为何覆盖不到真实按键
- patch changeset 一条，changeset 校验通过

### Git Commits

| Hash | Message |
|------|---------|
| `3be0b29` | fix(explorer): Quick Look's rotate keys never matched on Windows |
| `65d84fb` | chore(task): archive 12-09-quick-look-rotate-keys |

### Testing

- [OK] cargo test -p arke-app --bin arke quick_look: 25 passed
- [OK] cargo test -p arke-app --bin arke folder_views: 22 passed
- [OK] cargo test -p arke-app --bin arke tests::commands: 3 passed
- [OK] clippy: explorer.rs 改动行无新增诊断（仓库既有 pdfium/print_stderr 报错与本次无关）

### Status

[OK] **Completed**

### Next Steps

- 在运行中的 Arke（需重新编译）里按 Ctrl+Shift++ 确认真机生效


## Session 20: Quick Look 失焦保留设置项
<!-- trellis-session: v=2 fp=6031fdac9c1abe08 -->

**Date**: 2026-12-09
**Task**: Quick Look 失焦保留设置项
**Package**: arke-core
**Branch**: `main`

### Summary

新增设置项 keep_quick_look_on_blur（设置 › 预览，默认开启）：空格快速预览在 Arke 窗口失去焦点时保持打开，需按 Esc/空格手动关闭；关闭开关恢复失焦即关。视频播放、字幕选择器、导航关闭等既有例外不变。补七语言文案、changeset 与设置项默认/回写单测，并更新窗口失焦测试覆盖开关两态。

### Git Commits

| Hash | Message |
|------|---------|
| `5b0a3df` | feat(explorer): keep Quick Look open when the window loses focus |

### Status

[OK] **Completed**


## Session 21: PDF Quick Look deep zoom
<!-- trellis-session: v=2 fp=48ea1688850b4c41 -->

**Date**: 2026-12-09
**Task**: PDF Quick Look deep zoom
**Package**: arke-core
**Branch**: `main`

### Summary

Quick Look's PDF zoom ladder now ends at 800% (text stays at 300%). Past fitting, PDFium renders only the visible window (FPDF_RenderPageBitmap with a clipped start/size) and the crop is drawn over the whole-page base: 25% margin, 8192 side and 24M px budget, 10% shrink slack, page/rotation/zoom invalidation, FakeShell window records plus pixel tests and quick_look tests.

### Git Commits

| Hash | Message |
|------|---------|
| `ffa05eb` | feat(explorer): zoom Quick Look's PDF pages to 800 % with window renders |

### Status

[OK] **Completed**


## Session 22: Quick Look picture copy
<!-- trellis-session: v=2 fp=922b98c628f80c75 -->

**Date**: 2026-12-09
**Task**: Quick Look picture copy
**Package**: arke-core
**Branch**: `main`

### Summary

Right-click on a picture in Quick Look opens a one-row menu; Copy puts the shown picture on the clipboard as PNG plus a 24-bit CF_DIB flattened on white, so Excel pastes it as an image. Esc closes the menu before Quick Look, click-away and right-click elsewhere close it, and the list selection/scroll stay put. The patched gpui-pre-windows clipboard gained the CF_DIB path; tests cover the menu, the copy and the escape order.

### Git Commits

| Hash | Message |
|------|---------|
| `e83fe96` | feat(explorer): copy Quick Look pictures to the clipboard |

### Status

[OK] **Completed**


## Session 23: Quick Look video seek key repeat
<!-- trellis-session: v=2 fp=76e86509112398ad -->

**Date**: 2026-12-10
**Task**: Quick Look video seek key repeat
**Package**: arke-core
**Branch**: `main`

### Summary

Coalesced held arrow-key seeks at 150 ms with a 200 ms trailing send, held the bar on the asked spot until a frame landed, and verified the backward seek on a 10-minute long-GOP clip and the user's 2-hour 720p file.

### Git Commits

| Hash | Message |
|------|---------|
| `41fb5b4` | fix(preview): pace repeated Quick Look video seeks |
| `6571cad` | docs(trellis): record the Quick Look seek-repeat task |

### Status

[OK] **Completed**


## Session 24: Bootstrap backend specs
<!-- trellis-session: v=2 fp=717806e9d321b825 -->

**Date**: 2026-12-10
**Task**: Bootstrap backend specs
**Package**: arke-core
**Branch**: `main`

### Summary

Filled the Trellis backend specs from the real code for all seven workspace packages, removed the inapplicable database templates, merged the tool packages' error and logging rules into one quality guide, and archived 00-bootstrap-guidelines.

### Main Changes

- Rewrote directory-structure, error-handling, quality and logging guides for arke-core, arke-app, arke-indexd and arke-remote from current source paths
- Folded genfiles/genicon/xtask error and logging rules into a single quality guide; deleted database-guidelines from every package
- Updated all seven spec index files and marked the bootstrap checklist complete

### Git Commits

| Hash | Message |
|------|---------|
| `45fe2a1` | docs(trellis): fill backend specs for every workspace package |
| `b7700e4` | chore(task): archive 00-bootstrap-guidelines |

### Testing

- [OK] Placeholder scan: 0 occurrences of 'To be filled' / 'To fill' left in .trellis/spec
- [OK] Index link check: 0 broken links and 0 empty markdown files
- [OK] Git: spec commit 45fe2a1, archive commit b7700e4

### Status

[OK] **Completed**

### Next Steps

- Triage the 10 remaining in_progress Trellis tasks


## Session 25: Quick Look video playback controls
<!-- trellis-session: v=2 fp=256076d2e6293b06 -->

**Date**: 2026-12-10
**Task**: Quick Look video playback controls
**Package**: arke-app
**Branch**: `main`

### Summary

Gave Quick Look's video preview loop and auto-next, frame stepping, and eight speed presets with keys, and moved the loop and auto-next choices from the global preferences onto each Explorer window.

### Main Changes

- Protocol 4: VideoMeta carries frame_ms from the track frame rate (libVLC fps, then 33 ms) and VideoCommand/Command gain NextFrame
- L loops (one Seek(0)+Play per ended report), . and , step one frame with the position clamped to the duration, [ and ] walk eight speed presets
- Auto-next opens the next playable video after the cursor, skipping text, folders and remote placeholders; loop wins over it
- Loop and auto-next now live on Explorer (video_loop/video_autoplay_next) instead of prefs, so windows and parallel tests stay independent
- Menu rows, seven-language strings, the media-host spec and a minor changeset cover the new controls

### Git Commits

| Hash | Message |
|------|---------|
| `fd7df53` | feat(preview): add loop, frame step and auto-next to videos |
| `cac6a33` | chore(trellis): add the quick-look video playback task |
| `76803d4` | chore(task): archive 12-10-quick-look-video-playback |

### Testing

- [OK] cargo test -p arke-app --bin arke tests::preview_video: 81 passed
- [OK] cargo test -p arke-app --bin arke video_host::tests: 20 passed, 1 ignored; rate_tests: 2 passed
- [OK] cargo check --workspace and cargo fmt --all --check clean; cargo lint still fails on 272 pre-existing lints from the newer toolchain, none from this change

### Status

[OK] **Completed**


## Session 26: Quick Look video preview iteration
<!-- trellis-session: v=2 fp=dcf1e0db9697f5d6 -->

**Date**: 2026-12-10
**Task**: Quick Look video preview iteration
**Package**: arke-app
**Branch**: `feat/quick-look-video-iteration`

### Summary

Debounced stage-growth re-opens, idle-hid the floating controls, kept the video body with an unsupported notice, and labeled the video menu keys.

### Main Changes

- Debounce stage-growth re-opens over 320 ms and carry a pending picture click across the swap
- Hide floating controls after 2.5 s idle; bar hover, paused/starting/ended, menu and volume panel keep them; portrait stays permanent
- Keep PreviewBody::Video with an unsupported notice when playback fails, and refuse to start a player for it again
- Show L / [ ] / frame-step keycaps in the video menu and add the localized frame-step line

### Git Commits

| Hash | Message |
|------|---------|
| `9365f9a` | feat(preview): settle video resizes and hide idle controls |
| `0628be0` | docs(trellis): record the quick-look video preview iteration |

### Testing

- [OK] cargo test -p arke-app --bin arke tests::preview_video: 88 passed, 10 consecutive parallel runs
- [OK] cargo test -p arke-app --bin arke video_host::tests: 20 passed, 1 ignored
- [OK] ui_text_comes_from_locales passed; cargo check -p arke-app --bin arke passed

### Status

[OK] **Completed**

### Next Steps

- Push feat/quick-look-video-iteration and open a PR when ready


## Session 27: Quick Look video polish: immersive stepping, wheel volume, resume pill, tagged sidecars
<!-- trellis-session: v=2 fp=dd278e860f1f24d7 -->

**Date**: 2026-12-10
**Task**: Quick Look video polish: immersive stepping, wheel volume, resume pill, tagged sidecars
**Package**: arke-app
**Branch**: `main`

### Summary

Made the immersive modes steppable, the picture wheel a volume control, a remembered resume visible and reversible, and the sidecar matcher understand language tags.

### Main Changes

- Header chevrons (ql-header-prev/next) step items in theater and fullscreen through look_step, dead at both ends; the normal card keeps the footer's
- The wheel over the picture is 5% a notch with a 1.2 s percentage OSD, stops propagation so the list never scrolls, and a click on the OSD only hides it
- A volume above 0 set while muted lifts the mute: SetVolume then SetMuted(false), keeping the speaker click's order
- The resume pill (Resumed at 12:34 + Start over) appears only for remembered spots, clears on play/seek/step/click and after 8 s, and never on a resize re-open
- Sidecars accept .ssa/.vtt and <stem>.<tag> names, ranked exact-first then extension and tag, capped at 8

### Git Commits

| Hash | Message |
|------|---------|
| `9db4b33` | feat(preview): step, wheel volume, resume pill, tagged sidecars |
| `73ac943` | docs(trellis): record the quick-look video polish iteration |

### Testing

- [OK] cargo test -p arke-app --bin arke tests::preview_video: 96 passed
- [OK] cargo test -p arke-app --bin arke video_host::tests: 22 passed, 1 ignored
- [OK] cargo fmt --all --check clean; touched files add no clippy warning; full arke-app suite has 52 pre-existing environment failures (layout, recycle bin, DNS) and workspace clippy is red on pre-existing lints

### Status

[OK] **Completed**

### Next Steps

- Nothing outstanding for this iteration; release the minor changeset with the next version


## Session 28: Quick Look text: selection, find, in-place editing and IME
<!-- trellis-session: v=2 fp=db719feff0d7c31b -->

**Date**: 2026-12-10
**Task**: Quick Look text: selection, find, in-place editing and IME
**Package**: arke-app
**Branch**: `main`

### Summary

Text Quick Look gained selection, copy, find, in-place editing with IME and save; spec quick-look-text.md records it.

### Main Changes

- Quick Look on a text/code file can be selected (drag, Shift+arrows, Ctrl+A), copied, searched (Ctrl+F with hit highlighting), edited in place (Ctrl+E: typing, IME, paste, Enter, Backspace/Delete, undo/redo) and saved with Ctrl+S in the file's own encoding and line endings; unsaved text guards closing. Explorer implements EntityInputHandler registered from a canvas paint callback.

### Git Commits

| Hash | Message |
|------|---------|
| `3c8062e` | feat(preview): edit text in Quick Look with find, save and IME |
| `a38fb0c` | docs(trellis): record Quick Look text editing |
| `fd4b295` | chore(task): archive 12-10-quick-look-text-editing |

### Testing

- [OK] cargo check -p arke-app clean; cargo test -p arke-app --bin arke -- quick_look preview_text settings_search find --test-threads=1 -> 60 passed (including the new tests_quick_look_text.rs: select/copy, drag, find, edit+save, undo/redo, close guard, IME composition, find bar input).

### Status

[OK] **Completed**


## Session 29: Quick Look video: a long video no longer stalls the window
<!-- trellis-session: v=2 fp=613f301577585c99 -->

**Date**: 2026-12-11
**Task**: Quick Look video: a long video no longer stalls the window
**Package**: arke-app
**Branch**: `main`

### Summary

Quick Look's video playback stopped rebuilding the window under a card that covers it, coalesces frame bursts, and gives a video's frames one GPU texture instead of a new one each frame; spec media-hosts.md records the per-frame UI contract.

### Main Changes

- `Explorer::look_fills_window` (theater/fullscreen with a card up, false while the card fades out) leaves `list_body` and `render_preview_appearing` unbuilt; `#file-list` (focus and ~40 key handlers), the paper and the toasts stay, so keys, scroll and toasts survive the mode
- `MediaCache::keep` / `Pins::keep` copy a hidden view's last wishes into the frame (`Wishes: Clone`), so its thumbnails are pinned rather than evicted while the card is up
- `consume_video_events` drains the channel per wakeup and builds only the newest frame of a batch; the rest are dropped before any copy or upload, and one batch is one `cx.notify`
- `DirectXAtlasTextures::push_texture` gives a tile of 1 MP or more a texture two tiles tall (with a one-tile fallback if the allocator refuses), and `VideoView::previous` keeps the frame before `live` for one more frame: consecutive video frames alternate in one texture instead of the driver creating and freeing a ~15 MB texture per frame
- The first attempt skipped the whole paper and lost the list's focus, which took every key with it (the second `T` did nothing); `t_fills_the_window_and_gives_the_card_back` caught it, so the list's own element stays
- media-hosts.md records the contract; the task dir holds prd/design/implement

### Git Commits

| Hash | Message |
|------|---------|
| `3286062` | fix(preview): stop a long Quick Look video from stalling the window |
| `f6e7965` | docs(trellis): record the Quick Look video stutter fix |
| `62d5236` | chore(task): archive 12-11-quick-look-video-stutter |

### Testing

- [OK] `cargo check -p arke-app --all-targets` and `cargo check -p gpui-pre-windows` clean (only the pre-existing `vlc.rs` `as`-cast warnings); clippy reports nothing in the touched app files
- [OK] `cargo test -p arke-app --bins -- tests::preview_video media_budget`: 112 passed, including `theater_stops_building_the_list_it_hides` (rows absent in theater, back in the plain card) and `a_view_kept_without_drawing_keeps_its_wishes` (pins survive a kept view)
- [--] `test_video_frames_share_the_texture_they_alternate_in` (WARP) cannot run here: the `gpui-pre-windows` test target fails to compile with a pre-existing `#[test]` recursion-limit error in `directx_renderer.rs`; the atlas change therefore ships with a one-tile fallback
- [--] No real-window measurement: `ARKE_FRAME_LOG` run against the 16-hour 1080p30 sample needs the main desktop, which was not authorised this session

### Status

[OK] **Completed**


## Session 30: Shelf lock with password
<!-- trellis-session: v=2 fp=978ab2c9d79a5b60 -->

**Date**: 2026-12-11
**Task**: Shelf lock with password
**Package**: arke-core
**Branch**: `main`

### Summary

暂存架密码锁落地上线：UI 门禁（shelf.json v2 增加加盐迭代 SHA-256 lock 字段，路径仍明文），每次启动即锁定，会话内解锁全窗口共享；五模式密码对话框（解锁/设置/修改/移除/忘记重置），锁定态完全密封（条目/数量/复制移动清空/拖出全部隐藏，拖入与 Ctrl+Shift+A 拒绝并提示）；7 语言文案 + lock.svg 图标。修复加载期竞态（edited 与 lock_edited 分离、加载前不写盘）。验证：shelf 相关 31 测试全绿；全量 1995 过/13 失败均为环境或既有基线（中文排序 locale、DNS、81146fc 起的 i18n 守卫、串行态抖动，单独复跑 11 项通过）。工作区混有 Excel 压缩在途任务，提交经 hunk 级过滤仅含本任务 26 文件。spec 新增 arke-app/backend/shelf-lock.md。

### Git Commits

| Hash | Message |
|------|---------|
| `363d90d` | feat(shelf): lock the shelf behind a password |

### Status

[OK] **Completed**


## Session 31: 右键 Excel 压缩：ExcelCompressor 引擎移植
<!-- trellis-session: v=2 fp=87571fb734534f44 -->

**Date**: 2026-12-11
**Task**: 右键 Excel 压缩：ExcelCompressor 引擎移植
**Package**: arke-core
**Branch**: `main`

### Summary

实现 Arke 内右键单个 .xlsx 的「压缩 Excel」：三档选项面板（无损/均衡/极限 + 图片宽度/质量/PNG→JPEG + 保留隐藏表），后台原地压缩并保留唯一 .bak，负优化保护，取消/失败不留残留。引擎移植自归档 ExcelCompressor 到 arke-core::excel_compress（裁剪/类型优化/隐藏表/sharedStrings/孤立媒体/图片重压缩），复用归档队列与 OpCenter（op.compress_excel）。新增 core 18 + app 12 测试全绿；全量 app 1995/13/48，失败均为串行干扰或环境（中文 collation、DNS）与既有守卫基线，与本功能无关。沉淀 spec：arke-core/backend/excel-compress.md。

### Git Commits

| Hash | Message |
|------|---------|
| `34bb24e` | feat(explorer): compress .xlsx from the context menu |

### Status

[OK] **Completed**


## Session 32: Shelf unlock click gesture setting
<!-- trellis-session: v=2 fp=1cad47ba887d88d0 -->

**Date**: 2026-12-11
**Task**: Shelf unlock click gesture setting
**Package**: arke-core
**Branch**: `main`

### Summary

新增可选设置：锁定暂存架的解锁点击手势。Settings 增加 ShelfUnlockGesture{Double,Triple,Off}（serde snake_case、serde(other) 回退 Off、默认关）；设置页 Files→Shelf 小节三选一下拉（关闭/双击/三击）；开启后锁定行单击完全无反应，双击/三击达到次数直接弹密码对话框（不展开占位）；键盘/读屏、右键“解锁…”菜单、占位解锁按钮、窄轨均豁免；对话框 veil 忽略 click_count>1 的尾击，避免开框手势把自己关掉。7 语言 6 新键。验证：暂存架 40 测试、Settings 77 测试全绿；全量 2004 过/13 失败与上轮基线逐名一致（环境/既有）；fmt/clippy 干净。spec shelf-lock.md 增补手势契约。定向提交 b56550c（app.yml 经 hunk 过滤，未混入 Excel 在途改动）。

### Git Commits

| Hash | Message |
|------|---------|
| `b56550c` | feat(shelf): optional double or triple click to start unlocking |

### Status

[OK] **Completed**


## Session 33: Shelf idle auto-lock setting
<!-- trellis-session: v=2 fp=bf55f041f557471a -->

**Date**: 2026-12-11
**Task**: Shelf idle auto-lock setting
**Package**: arke-core
**Branch**: `main`

### Summary

新增可选设置：暂存架闲置自动上锁。Settings 增加 ShelfIdleLock{Min3,Min7,Min10,Min30,Off}（serde snake_case、serde(other) 回退 Off、默认关）；设置页 Shelf 分组新增下拉（关闭/3/7/10/30 分钟）。ShelfStore 维护 last_input+idle_until 截止时间与单一定时任务：解锁即武装，任意 Arke 窗口键鼠/滚轮输入后移截止时间，到点与“立即锁定”相同地封存全部窗口；手动上锁/移除密码/重置/关闭设置均撤销计时；Workspace 根节点挂输入钩子并观察 SettingsStore 变更重新武装。测试利用 GPUI 虚拟时钟 advance_clock 确定性验证（到点自锁、输入推迟、设置开关、输入钩子、设置页五项、settings round-trip）；shelf 47 测试、settings 80 测试全绿；全量 2011/13/48 与基线名单一致（均环境性）。spec shelf-lock.md 增补闲置契约。提交 ea68aa9（工作区干净，无需 hunk 过滤）。

### Git Commits

| Hash | Message |
|------|---------|
| `ea68aa9` | feat(shelf): optional idle auto-lock after 3, 7, 10 or 30 minutes |

### Status

[OK] **Completed**


## Session 34: 图片右键菜单格式转换
<!-- trellis-session: v=2 fp=a1eb5eca96c3c061 -->

**Date**: 2026-12-12
**Task**: 图片右键菜单格式转换
**Package**: arke-core
**Branch**: `main`

### Summary

新增右键“格式转换”子菜单：单选或多选可解码图片（png/jpg/jpeg/jfif/gif/bmp/webp/tif/tiff）可导出为 PNG/JPEG/WebP/BMP/TIFF 新文件，原图保留、重名自动编号。新模块 arke-core::image_convert 用 decode_photo(u32::MAX) 全尺寸解码（内容嗅探、EXIF 转正），JPEG 质量 90 透明铺白、WebP 无损、BMP/TIFF RGBA；逐张内存编码后写 .partial + 改名，失败不留半成品。App 侧 MenuCommand::ConvertImage、ArchiveKind::ConvertImage、start_convert/handle_convert_done、op.convert_image，经归档队列后台执行并支持取消；批量跳过已是目标格式的源，多产物合并为一步撤销，单产物选中并进入改名。菜单纳入 Settings 右键菜单排序/隐藏（DEFAULT 与 MENU_PREFS 同步），7 语言文案与访问键。新增 core 11 + app 8 测试全绿；access_tests 16、menu_customize 5 及菜单/压缩/合并/远程等模块全绿；全量 core 629/3、app 2024/11，失败均为既有环境基线（DNS、中文 collation、进程内 DLL/全局态，单跑 11 项通过）。顺带把 tests_quick_look_text.rs 两处裸中文改为转义，修复 81146fc 起的 ui_text_comes_from_locales 守卫基线失败。沉淀 spec：arke-core/backend/image-convert.md。

### Git Commits

| Hash | Message |
|------|---------|
| `68a3ca4` | feat(explorer): convert images to another format from the context menu |

### Status

[OK] **Completed**


## Session 35: 图片转 ICO 图标
<!-- trellis-session: v=2 fp=2ffb89d432748701 -->

**Date**: 2026-12-12
**Task**: 图片转 ICO 图标
**Package**: arke-core
**Branch**: `main`

### Summary

「格式转换」子菜单新增 ICO 目标：图片等比缩到 ≤256×256（不放大）后居中铺透明方形，用 image 的 IcoEncoder 写单帧 PNG 压缩 RGBA 图标；ICO 仅作目标，.ico 不作为转换源。工作区 image 依赖启用 ico 特性；新增 menu.convert_ico/access.convert_ico 7 语言文案并登记 convert_sub 访问键测试；未发布 changeset 三种语言补 ICO。core 新增 2 测试（透明方形、256 上限）、app 新增 1 端到端（PNG→ICO 读回），core 13/app 9 全绿；access_tests 16 与本地化守卫通过；全量 core 631/3、app 2025/11 与既有環境基线逐名一致；fmt 干净、本次文件 clippy 无告警。spec image-convert.md 增补 ICO 契约。

### Git Commits

| Hash | Message |
|------|---------|
| `88580d9` | feat(explorer): convert images to ICO icons from the context menu |

### Status

[OK] **Completed**


## Session 36: Custom text extension preview
<!-- trellis-session: v=2 fp=92039e456438807b -->

**Date**: 2026-12-12
**Task**: Custom text extension preview
**Package**: arke-core
**Branch**: `main`

### Summary

Added Settings > Files > Custom text extensions: a comma/semicolon/space separated list, saved normalized (lowercase, dotless, unique), that makes the preview pane and Quick Look read matching files as plain text (no Markdown, no highlighting) ahead of every built-in kind. Open previews re-read when an edited list changes whether the previewed file is covered. Tests: core parser, app Quick Look (unknown/Markdown/image suffixes plus the live settings update), field normalization and settings round-trip; spec text-detection note updated.

### Git Commits

| Hash | Message |
|------|---------|
| `7860b35` | feat(settings): preview custom extensions as plain text |

### Status

[OK] **Completed**


## Session 37: CAD DWG/DXF Quick Look (acadrust)
<!-- trellis-session: v=2 fp=3ef7f594b873a550 -->

**Date**: 2026-12-12
**Task**: CAD DWG/DXF Quick Look (acadrust)
**Package**: arke-core
**Branch**: `main`

### Summary

Added DWG/DXF space preview: arke-core::cad compiles acadrust 0.6.9 model-space geometry (layers, ByLayer/ByBlock, deduplicated blocks, arrays, spline flattening, budgets) into paths/text/instances; explorer_cad writes a white-paper SVG (near-white ink -> dark, per-colour paths, defs/use, system-font text) and GPUI's SvgRenderer rasterizes it at 2048 px, reusing image zoom/pan. New FileKind::Cad, ft-cad glyph, type.dwg/type.dxf in 7 locales, no raster dims in details, content search skips drawings, MPL-2.0 notices + regenerated license list, changeset. Verified: core nextest 639/640 (only pre-existing DNS env failure), CAD unit+integration tests green incl. pixel assertions, real Quireloft sample DWG/DXF rendered identically; full workspace run 2763/2786 with only known environment baseline failures.

### Git Commits

| Hash | Message |
|------|---------|
| `184e40d` | feat(preview): preview DWG and DXF drawings in Quick Look |

### Status

[OK] **Completed**


## Session 38: Shelf idle lock folds its sidebar group
<!-- trellis-session: v=2 fp=fa87679e69736553 -->

**Date**: 2026-12-12
**Task**: Shelf idle lock folds its sidebar group
**Package**: arke-core
**Branch**: `main`

### Summary

Folded the shelf's sidebar group when the idle auto-lock seals it: ShelfStore::idle_fired bumps a new auto_lock_serial before lock, and every Workspace observes it and closes the group (close_shelf with the chevron's usual cue, pending item-click wait cancelled), so the padlock row is not left open on an unattended screen. Manual 'Lock now', password set/change/remove, a startup-sealed shelf and unlocking leave the open/closed state alone. Tests: two new GPUI cases (the idle seal folds heading/items and a click reopens the padlock; Lock now keeps the group open) with tests::shelf_lock 21/21 green, fmt clean, no new clippy findings; shelf-lock spec and a changeset added.

### Git Commits

| Hash | Message |
|------|---------|
| `1089d58` | feat(shelf): fold the group when the idle lock seals it |

### Status

[OK] **Completed**


## Session 39: Update downloads go through the R2 mirror first
<!-- trellis-session: v=2 fp=23aebf78922d0fbe -->

**Date**: 2026-12-14
**Task**: Update downloads go through the R2 mirror first
**Package**: arke-app
**Branch**: `main`

### Summary

Measured why update downloads crawl for some users: GitHub is unreachable or ~13 KB/s on those networks, while the project's own R2 bucket serves the same file at 236-540 KB/s. Added update_mirror.rs so download_to tries https://xarke.180402.xyz/releases/v<version>/<asset> first (Range resume, 32 KB/s floor after a 15 s warm-up, release-size check, mirror .minisig and .sha256), falling back to the unchanged route/GitHub path; a caller stop never falls back and a failed mirror's .part is deleted. Publishing via cargo xtask mirror <version> [--from-github|--bucket|--dry-run] with 3 retries on GitHub's flaky asset TLS; ARKE_RELEASES_MIRROR baked in by cargo xtask build only. Verified: 56 update tests, 28 xtask tests, fmt clean, mirror dry-runs (8 local keys, 24 GitHub keys), missing-.minisig exits with a clear error. Not done: cf is not on this machine, so nothing is uploaded yet.

### Main Changes

- 新增 update_mirror.rs：镜像 URL、续传下载、慢速/大小判定、镜像 minisig + sha256 校验；download_to 先镜像后回退
- 新增 cargo xtask mirror，把 exe/安装包与 .sha256/.minisig 传到 R2 releases/v<version>/，--from-github 从已发布 Release 拉取并校验

### Git Commits

| Hash | Message |
|------|---------|
| `9c62f65e` | feat(update): download from the R2 mirror first |
| `251147ef` | chore(task): archive 12-14-update-r2-mirror |

### Testing

- [OK] cargo nextest run -p arke-app -- update 56/56；-p xtask 28/28；cargo fmt --check 通过
- [OK] cargo xtask mirror 0.43.4 --dry-run 与 --from-github --dry-run（24 个键）通过；本机无 cf，未真正上传

### Status

[OK] **Completed**

### Next Steps

- 在有 cf 的机器上跑 cargo xtask mirror 0.43.4 --from-github 上传 24 个对象；P1 多路分段下载作为下一个任务


## Session 40: Update downloads run in parallel pieces with a speed readout
<!-- trellis-session: v=2 fp=468cd5a98acf9441 -->

**Date**: 2026-12-14
**Task**: Update downloads run in parallel pieces with a speed readout
**Package**: arke-core
**Branch**: `main`

### Summary

Segmented update downloads: update_fetch.rs probes Range support, splits big assets into 8/4/2 pieces written at their own offsets, resumes from a .part.map, and falls back to one connection on any failure; the About page shows the speed and the time left.

### Main Changes

- update_fetch.rs: Range probe, parts_for (16/8/4 MB -> 8/4/2), .part.map resume, write_at segments, first error stops the rest, single-connection retry; Download { done, total, rate }
- update.rs, update_mirror.rs, update_quiet.rs: progress carries Download; Stop::Caller never falls back; keep_pending keeps a partial download's .part.map with it
- UI: update.downloading_speed in seven languages, format_speed/eta_of in workspace_update.rs (m:ss, h:mm:ss, none past a day)

### Git Commits

| Hash | Message |
|------|---------|
| `9322f3a2` | feat(update): download in parallel pieces with a speed and ETA readout |

### Testing

- [OK] nextest -p arke-app -- update 64/64; -p xtask 28/28; fmt clean; xtask i18n status 1663 keys in all seven
- [OK] live comparison (ignored test, GitHub asset through the local proxy, 60,052,480 bytes): one connection 199.6 s (294 KB/s), 8 pieces 60.4 s (971 KB/s), 3.30x, byte-identical
- [OK] full suite 2060/2082; the three failures (Windows collation, win_inuse x2) and the timeouts are pre-existing on this machine

### Status

[OK] **Completed**

### Next Steps

- Upload the mirror objects with 'cargo xtask mirror <version> --from-github' on a machine with cf — R2 still holds nothing
- Ship 0.43.5 so installed copies get both the mirror and the parallel downloader


## Session 41: Preview Outlook .msg mail with Space
<!-- trellis-session: v=2 fp=096caab8c39a8db1 -->

**Date**: 2026-12-15
**Task**: Preview Outlook .msg mail with Space
**Package**: arke-core
**Branch**: `main`

### Summary

A self-built compound-file reader turns an Outlook .msg into FileKind::Mail and one card (subject, From/To/Cc, date, body blocks, named attachments) shared by the pane and Quick Look.

### Main Changes

- crates/core/src/mail.rs: CFB reader (FAT/miniFAT/DIFAT, directory tree, mini stream), MAPI property streams (case-insensitive names, 001F then 001E), sender/to/cc/date, body 1000 -> 1009 (LZFu and plain RTF) -> 1013, named attachments only, limits 50 MB/50 files
- FileKind::Mail: filetype/format/dirsize/content, type.mail in seven languages, ft-mail.svg envelope and theme hue
- explorer_mail.rs: MailView, load_mail, mail_column shared by the pane and Quick Look (zoom, scrollbar), details rows; office blocks_of extracted
- spec: arke-core and arke-app backend mail-preview.md plus index rows; changeset minor

### Git Commits

| Hash | Message |
|------|---------|
| `87ded433` | feat(preview): preview Outlook .msg mail in the pane and Quick Look |
| `965e196f` | chore(task): archive 12-15-quicklook-msg-mail |

### Testing

- [OK] [OK] cargo test -p arke-core --lib mail:: 13/13; cargo test -p arke-core --lib 662 passed, 3 pre-existing real-FS/shell failures
- [OK] [OK] cargo test -p arke-app --bin arke -- locale 4/4 (every key in seven languages); cargo fmt --all --check clean; cargo check -p arke-app
- [OK] [WARN] cargo lint and the parallel preview filter stay red on untouched code (clippy 1.100.0 pedantic findings; 8 layout tests fail the same way at HEAD); mail.rs and explorer_mail.rs are lint-clean
- [OK] [OK] real messages through the same algorithm (PowerShell): 74 KB and 171 KB, subject/sender/7 and 4 recipients/478 and 16641 char bodies/1 and 2 named inline images, plain RTF in both

### Status

[OK] **Completed**

### Next Steps

- Open a real .msg in Arke on Windows, press Space, scroll, zoom, Esc
- Decide whether inline images should be filtered out of the attachment list by PR_ATTACH_METHOD/content-id


## Session 42: Fix Excel preview contrast in dark mode
<!-- trellis-session: v=2 fp=4b2b5d57fb4022a2 -->

**Date**: 2026-12-19
**Task**: Fix Excel preview contrast in dark mode
**Package**: arke-app
**Branch**: `main`

### Summary

Dark-mode workbook cells pick text and border colours against their actual backdrop: light fills get dark ink, unfilled and dark cells keep the app ink, low-contrast authored colours are lifted or darkened with hue kept, black borders turn visible grey, and default gridlines are stronger. Light themes stay verbatim.

### Main Changes

- explorer_office.rs: dark_sheet_ink, dark_sheet_border, readable_ink, light_shift and luminance/contrast helpers (3:1 keep floor, 4.5:1 text target, neutral greys map to app ink, tinted colours shift in linear light); sheet_grid_line uses line_strong in dark themes
- theme.rs: sheet_paper() backdrop and light_text() ink for light fills in dark mode
- spec: arke-app excel-preview.md plus index row; changeset patch 1797642251

### Git Commits

| Hash | Message |
|------|---------|
| `f584946e` | fix(preview): keep Excel cell text and borders readable in dark mode |

### Testing

- [OK] [OK] cargo fmt --all -- --check clean; nextest preview::office 4/4 (3 new colour tests), tests::preview_shelf 18/18, theme:: 11/11
- [OK] [WARN] clippy: no new warnings in changed regions; pre-existing pedantic and unsafe-comment lints remain at HEAD
- [OK] [WARN] visual check on the reported xlsx pending (file not found locally)

### Status

[OK] **Completed**

### Next Steps

- Open the reported EQ-500P707H06-JTE-HC.xlsx in Arke dark mode to confirm row 5 text reads clearly


## Session 43: 搜索功能支持拼音搜索中文
<!-- trellis-session: v=2 fp=46baf307654fd793 -->

**Date**: 2026-12-19
**Task**: 搜索功能支持拼音搜索中文
**Package**: arke-core
**Branch**: `feat/pinyin-search`

### Summary

引入 ib-matcher 0.4 实现 crates/core/src/pinyin.rs，打通当前文件夹过滤、子文件夹搜索、整机内置索引/Overlay/排名/访问历史、Ctrl+T 与命令面板高亮以及设置搜索的中文拼音匹配；保持 Everything 单索引与透传契约并更新 7 语种说明、第三方许可与 spec 文档。

### Git Commits

| Hash | Message |
|------|---------|
| `691b025f` | feat(search): support Chinese pinyin matching across search entries |

### Status

[OK] **Completed**
