//! Tabs on top (#533, #541): tabs size to their titles between a readable floor and a cap, the
//! strip scrolls when they no longer fit, and the close button's room is always reserved so it
//! never shifts a tab (`workspace_tabstrip.rs`).

use std::sync::Arc;

use gpui::{Bounds, Modifiers, MouseButton, Pixels, Point, px, size};

use super::*;
use crate::theme;

/// Every tab shows this folder name, the title measured in #533.
const NAME: &str = "Quarterly Reports 2026";

fn settle(cx: &mut VisualTestContext) {
    for _ in 0..4 {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }
}

fn folder(ix: usize) -> String {
    format!(r"C:\q{ix}\{NAME}")
}

fn bounds(cx: &mut VisualTestContext, selector: &'static str) -> Bounds<Pixels> {
    cx.debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} drawn"))
}

/// `debug_bounds` takes static names.
fn tab_part(part: &str, ix: usize) -> &'static str {
    Box::leak(format!("{part}-{ix}").into_boxed_str())
}

/// Opens tabs on folders `from..to` after the ones already open, each waited on to list.
fn open_more(ws: &Entity<Workspace>, cx: &mut VisualTestContext, from: usize, to: usize) {
    for ix in from..to {
        let path = folder(ix);
        ws.update_in(cx, |ws, window, cx| {
            let at = ws.tab_views().count();
            ws.open_tab(PathBuf::from(&path), at, true, window, cx);
        });
        let view = ws.update(cx, |ws, _| ws.active_view().clone());
        wait_until(cx, &view, "load", loaded(&path));
    }
}

/// Tabs on top with `tabs` tabs open (of `folders` folders named [`NAME`]) in a window `width`
/// wide; the first tab is active.
fn strip_with_tabs(
    cx: &mut TestAppContext,
    folders: usize,
    tabs: usize,
    width: f32,
) -> (Entity<Workspace>, &mut VisualTestContext) {
    let fs = FakeFs::new();
    for ix in 0..folders {
        fs.insert_many(folder(ix), 1);
    }
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::new(FakeShell::default()), &folder(0));
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(&folder(0)));
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(
                |st| st.tab_layout = crate::settings::TabLayout::Horizontal,
                cx,
            );
        });
    });
    open_more(&ws, cx, 1, tabs);
    ws.update_in(cx, |ws, window, cx| ws.activate(0, window, cx));
    cx.simulate_resize(size(px(width), px(700.)));
    settle(cx);
    (ws, cx)
}

/// Tabs on top for folders with titles `names` in a window `width` wide; the first tab is active.
fn strip_with_named_tabs<'a>(
    cx: &'a mut TestAppContext,
    names: &[&str],
    width: f32,
) -> (Entity<Workspace>, &'a mut VisualTestContext) {
    let fs = FakeFs::new();
    let paths: Vec<String> = names
        .iter()
        .enumerate()
        .map(|(ix, name)| format!(r"C:\n{ix}\{name}"))
        .collect();
    for path in &paths {
        fs.insert_many(path, 1);
    }
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::new(FakeShell::default()), &paths[0]);
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(&paths[0]));
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(
                |st| st.tab_layout = crate::settings::TabLayout::Horizontal,
                cx,
            );
        });
    });
    for path in paths.iter().skip(1) {
        ws.update_in(cx, |ws, window, cx| {
            let at = ws.tab_views().count();
            ws.open_tab(PathBuf::from(path), at, true, window, cx);
        });
        let view = ws.update(cx, |ws, _| ws.active_view().clone());
        wait_until(cx, &view, "load", loaded(path));
    }
    ws.update_in(cx, |ws, window, cx| ws.activate(0, window, cx));
    cx.simulate_resize(size(px(width), px(700.)));
    settle(cx);
    (ws, cx)
}

/// How wide `text` is in the UI font at the tabs' size.
fn text_width(cx: &mut VisualTestContext, text: &str) -> Pixels {
    cx.update(|window, _| {
        let run = gpui::TextRun {
            len: text.len(),
            font: theme::ui_font_at(gpui::FontWeight::NORMAL),
            color: gpui::Hsla::default(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        window
            .text_system()
            .shape_line(
                gpui::SharedString::from(text.to_owned()),
                theme::fs_14(),
                &[run],
                None,
            )
            .width
    })
}

/// The first `chars` characters of the title and the ellipsis after them.
fn title_start(cx: &mut VisualTestContext, chars: usize) -> Pixels {
    let start: String = NAME.chars().take(chars).collect();
    text_width(cx, &format!("{start}\u{2026}"))
}

fn offset(ws: &Entity<Workspace>, cx: &mut VisualTestContext) -> Pixels {
    ws.update(cx, |ws, _| ws.strip_offset_for_test())
}

fn press(cx: &mut VisualTestContext, at: Point<Pixels>) {
    cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    settle(cx);
}

/// #533: twelve tabs in a 1200 px window used to shrink to "Qu…". They now stop at the minimum
/// width and the strip scrolls, so every title keeps ten characters (the close button's room is
/// reserved on all of them).
#[gpui::test]
fn many_tabs_keep_readable_titles(cx: &mut TestAppContext) {
    let (ws, cx) = strip_with_tabs(cx, 12, 12, 1200.);
    assert!(
        ws.update(cx, |ws, _| ws.strip_max_offset_for_test()) > px(0.),
        "twelve tabs overflow the strip"
    );
    let room = title_start(cx, 10);
    for ix in 0..12 {
        let tab = bounds(cx, tab_part("tab", ix));
        assert!(
            tab.size.width >= theme::scaled_px(160.) - px(0.5),
            "tab {ix} stops at the minimum width: {tab:?}"
        );
        let title = bounds(cx, tab_part("tab-title", ix)).size.width;
        assert!(
            title >= room,
            "tab {ix}'s title has {title:?}, wanted at least {room:?}"
        );
    }
}

/// The close button's room is always kept free on a top tab: whether the button shows (the active
/// tab or the one under the pointer) or not, the tab and its title keep the same width, so
/// hovering never jumps the tab strip.
#[gpui::test]
fn the_close_button_never_changes_a_tab_width(cx: &mut TestAppContext) {
    let (_ws, cx) = strip_with_tabs(cx, 3, 3, 1200.);
    let tab_active = bounds(cx, "tab-0");
    let tab_inactive = bounds(cx, "tab-1");
    assert!(
        (tab_active.size.width - tab_inactive.size.width).abs() < px(0.5),
        "the tabs are as wide: {tab_active:?} and {tab_inactive:?}"
    );
    let active = bounds(cx, "tab-title-0").size.width;
    let inactive = bounds(cx, "tab-title-1").size.width;
    assert!(
        (active - inactive).abs() < px(0.5),
        "the active title ({active:?}) and the inactive one ({inactive:?}) have the same room"
    );

    // The pointer on the inactive tab: its close button shows and nothing shifts.
    let tab = tab_inactive;
    let at = Point::new(tab.left() + px(20.), tab.center().y);
    cx.simulate_mouse_move(at, None, Modifiers::none());
    settle(cx);
    let hovered_tab = bounds(cx, "tab-1");
    let hovered_title = bounds(cx, "tab-title-1");
    assert!(
        (hovered_tab.size.width - tab_inactive.size.width).abs() < px(0.5),
        "the hovered tab keeps its width: {hovered_tab:?}, {tab_inactive:?}"
    );
    assert!(
        (hovered_title.size.width - inactive).abs() < px(0.5),
        "the hovered title keeps its room: {hovered_title:?}, {inactive:?}"
    );

    // And back once the pointer leaves the strip.
    cx.simulate_mouse_move(Point::new(px(600.), px(500.)), None, Modifiers::none());
    settle(cx);
    let left_tab = bounds(cx, "tab-1");
    let left = bounds(cx, "tab-title-1").size.width;
    assert!(
        (left_tab.size.width - tab_inactive.size.width).abs() < px(0.5)
            && (left - inactive).abs() < px(0.5),
        "nothing moved when the pointer left: {left_tab:?}, {left:?}"
    );
}

/// Top tabs follow their titles: a short title takes only its icon, title and padding, a longer
/// one grows up to the cap, and a title past the cap is truncated (its full path stays on hover).
#[gpui::test]
fn top_tabs_size_to_their_titles_up_to_a_cap(cx: &mut TestAppContext) {
    const LONG: &str =
        "A Very Long Folder Name That Goes On And On Well Past The Maximum Tab Width Cap";
    let (ws, cx) = strip_with_named_tabs(
        cx,
        &["Local", "tasks", "Quarterly Reports 2026", LONG],
        1400.,
    );
    let short = bounds(cx, "tab-0").size.width;
    let another_short = bounds(cx, "tab-1").size.width;
    let medium = bounds(cx, "tab-2").size.width;
    let long = bounds(cx, "tab-3").size.width;

    assert!(
        short < theme::scaled_px(200.) - px(40.),
        "a short title no longer fills the old fixed 200 px tab: {short:?}"
    );
    let needed = theme::s_8()
        + theme::icon()
        + theme::s_8()
        + text_width(cx, "Local").ceil()
        + theme::s_6()
        + (theme::s_20() + theme::s_4());
    assert!(
        (short - needed).abs() < px(1.),
        "the short tab is only its icon, title, padding and reserved close room: {short:?}, wanted {needed:?}"
    );
    assert!(
        (short - another_short).abs() < px(12.),
        "short titles of similar length make similar tabs: {short:?} and {another_short:?}"
    );
    assert!(
        medium > short + px(40.),
        "a longer title makes a wider tab: {medium:?} against {short:?}"
    );
    assert!(
        long > medium,
        "the longest title is wider still, up to the cap: {long:?} against {medium:?}"
    );
    assert!(
        (long - theme::scaled_px(260.)).abs() < px(0.5),
        "a long title stops at the cap: {long:?}"
    );
    let long_title = bounds(cx, "tab-title-3").size.width;
    assert!(
        long_title < text_width(cx, LONG) - px(40.),
        "past the cap the title is truncated: {long_title:?} of {:?}",
        text_width(cx, LONG)
    );

    // The full path is still available on hover.
    let tip = ws.update(cx, |ws, cx| ws.tab_tip(3, cx));
    assert!(
        tip.as_deref().is_some_and(|tip| tip.ends_with(LONG)),
        "the long tab keeps its full path as its tip: {tip:?}"
    );
    let tab = bounds(cx, "tab-3");
    cx.simulate_mouse_move(tab.center(), None, Modifiers::none());
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(800));
    settle(cx);
    assert!(
        cx.debug_bounds("tooltip-card").is_some(),
        "hovering a truncated top tab shows its full path"
    );
}

/// Many long tabs still shrink to the readable minimum and then scroll sideways, while the new tab
/// button stays in the strip.
#[gpui::test]
fn many_dynamic_tabs_shrink_and_scroll(cx: &mut TestAppContext) {
    const LONG: &str =
        "A Very Long Folder Name That Goes On And On Well Past The Maximum Tab Width Cap";
    let names = vec![LONG; 10];
    let (ws, cx) = strip_with_named_tabs(cx, &names, 700.);
    assert!(
        ws.update(cx, |ws, _| ws.strip_max_offset_for_test()) > px(0.),
        "ten long tabs overflow the strip and scroll"
    );
    for ix in 0..10 {
        let width = bounds(cx, tab_part("tab", ix)).size.width;
        assert!(
            width >= theme::scaled_px(160.) - px(0.5),
            "tab {ix} stops shrinking at the readable minimum: {width:?}"
        );
        assert!(
            width < theme::scaled_px(260.) - px(1.),
            "tab {ix} shrank below the capped width: {width:?}"
        );
    }
    let strip = bounds(cx, "tab-strip");
    let new_tab = bounds(cx, "strip-new-tab");
    assert!(
        new_tab.right() <= strip.right() + px(0.5),
        "the new tab button stays inside the strip: {new_tab:?} in {strip:?}"
    );
}

/// Whether the strip can scroll back and forward, as its buttons show it.
fn edges(ws: &Entity<Workspace>, cx: &mut VisualTestContext) -> (bool, bool) {
    ws.update(cx, |ws, _| ws.strip_edges_for_test())
}

/// #541: the scroll buttons show only while the tabs overflow, sit at both ends of the tabs, are
/// dimmed at the ends, and step the strip about a tab at a time.
#[gpui::test]
fn scroll_buttons_show_when_the_tabs_overflow(cx: &mut TestAppContext) {
    let (ws, cx) = strip_with_tabs(cx, 14, 3, 1200.);
    assert!(
        cx.debug_bounds("strip-scroll-left").is_none()
            && cx.debug_bounds("strip-scroll-right").is_none(),
        "three tabs fit: no buttons"
    );

    open_more(&ws, cx, 3, 14);
    ws.update_in(cx, |ws, window, cx| ws.activate(0, window, cx));
    settle(cx);
    let tabs = bounds(cx, "tab-strip-tabs");
    let left = bounds(cx, "strip-scroll-left");
    let right = bounds(cx, "strip-scroll-right");
    assert!(
        left.right() <= tabs.left() + px(0.5) && right.left() >= tabs.right() - px(0.5),
        "the buttons at both ends of the tabs: {left:?} {tabs:?} {right:?}"
    );
    assert_eq!(offset(&ws, cx), px(0.), "the first tab, active, is in view");
    assert_eq!(edges(&ws, cx), (false, true), "only forward at the start");

    // Back at the start does nothing.
    press(cx, left.center());
    assert_eq!(offset(&ws, cx), px(0.));

    // Forward: about one tab.
    let step = bounds(cx, "tab-1").size.width + theme::s_4();
    press(cx, right.center());
    let moved = -offset(&ws, cx);
    assert!(
        moved > px(0.) && moved <= step + px(1.),
        "one press moves about a tab: {moved:?} of {step:?}"
    );
    assert_eq!(edges(&ws, cx), (true, true));

    // On to the end, where forward stops.
    let max = ws.update(cx, |ws, _| ws.strip_max_offset_for_test());
    for _ in 0..20 {
        if offset(&ws, cx) <= -max + px(0.5) {
            break;
        }
        let at = bounds(cx, "strip-scroll-right").center();
        press(cx, at);
    }
    assert!(offset(&ws, cx) <= -max + px(0.5), "the end is reached");
    assert_eq!(edges(&ws, cx), (true, false), "only back at the end");
    let end = offset(&ws, cx);
    let at = bounds(cx, "strip-scroll-right").center();
    press(cx, at);
    assert_eq!(offset(&ws, cx), end, "forward at the end does nothing");
    let last = tab_part("tab", 13);
    let last_tab = bounds(cx, last);
    assert!(
        last_tab.right() <= tabs.right() + px(1.),
        "the last tab shows: {last_tab:?} in {tabs:?}"
    );

    // Back steps toward the start again.
    let at = bounds(cx, "strip-scroll-left").center();
    press(cx, at);
    assert!(offset(&ws, cx) > end, "back moves toward the start");

    // Switching tabs still brings the active one into view.
    for ix in [5, 0] {
        ws.update_in(cx, |ws, window, cx| ws.activate(ix, window, cx));
        settle(cx);
    }
    let first = bounds(cx, "tab-0");
    assert!(
        first.left() >= tabs.left() - px(1.),
        "the active tab is scrolled into view: {first:?} in {tabs:?}"
    );

    // Fewer tabs again: the buttons go.
    for _ in 0..11 {
        ws.update_in(cx, |ws, window, cx| {
            let last = ws.tab_views().count() - 1;
            ws.close_tab(last, window, cx);
        });
    }
    settle(cx);
    assert!(
        cx.debug_bounds("strip-scroll-left").is_none()
            && cx.debug_bounds("strip-scroll-right").is_none(),
        "three tabs fit again: no buttons"
    );
}
