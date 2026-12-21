//! GPUI tests for Quick Look's wheel and zoom.

use super::*;
use crate::explorer::{IconSize, PreviewBody, ViewMode};
use gpui::{Modifiers, MouseButton, Pixels, ScrollDelta, ScrollEvent, point, px};

fn previewed(v: &Explorer) -> bool {
    v.preview
        .as_ref()
        .is_some_and(|p| !matches!(p.body, PreviewBody::Loading(_)))
}

/// A folder with a long text file and enough other items for the list to scroll.
fn long_text_folder() -> Arc<FakeFs> {
    let fs = FakeFs::new();
    let mut entries = vec![file("a.txt", 4000)];
    entries.extend((0..200).map(|i| file(&format!("z{i:03}.bin"), 1)));
    fs.insert_dir(r"C:\q", entries);
    let text = (0..400)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    fs.set_content(Path::new(r"C:\q\a.txt"), text.into_bytes());
    fs
}

/// Quick Look open on the long text file.
fn long_text(cx: &mut TestAppContext) -> (Entity<Explorer>, &mut VisualTestContext) {
    let (view, cx) = setup(
        cx,
        long_text_folder(),
        Arc::new(FakeShell::default()),
        r"C:\q",
    );
    wait_until(cx, &view, "load", loaded(r"C:\q"));
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    cx.simulate_keystrokes("down space");
    wait_until(cx, &view, "text previewed", previewed);
    cx.run_until_parked();
    (view, cx)
}

/// The wheel over Quick Look's stage at `position`: `lines` (negative = down), with `modifiers`.
fn wheel_at(
    cx: &mut VisualTestContext,
    position: gpui::Point<Pixels>,
    lines: f32,
    modifiers: Modifiers,
) {
    cx.simulate_event(ScrollEvent {
        position,
        delta: ScrollDelta::Lines(point(0., lines)),
        modifiers,
        ..ScrollEvent::default()
    });
    cx.run_until_parked();
}

/// The wheel over Quick Look's stage: `lines` (negative = down), with `modifiers`.
fn wheel(cx: &mut VisualTestContext, lines: f32, modifiers: Modifiers) {
    let center = cx
        .debug_bounds("ql-stage")
        .expect("Quick Look should be drawn")
        .center();
    wheel_at(cx, center, lines, modifiers);
}

fn ctrl() -> Modifiers {
    Modifiers {
        control: true,
        ..Modifiers::default()
    }
}

/// Renders a few frames so layout info and pane boxes settle.
fn settle(cx: &mut VisualTestContext) {
    for _ in 0..4 {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }
}

/// A pane's layout and icon size.
fn layout(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> (ViewMode, IconSize) {
    view.update(cx, |v, _| (v.view_mode, v.icon_size))
}

/// A point inside both drawn boxes.
fn overlap_center(a: gpui::Bounds<Pixels>, b: gpui::Bounds<Pixels>) -> gpui::Point<Pixels> {
    let left = a.left().max(b.left());
    let right = a.right().min(b.right());
    let top = a.top().max(b.top());
    let bottom = a.bottom().min(b.bottom());
    assert!(
        left < right && top < bottom,
        "boxes don't overlap: {a:?} / {b:?}"
    );
    point((left + right) / 2., (top + bottom) / 2.)
}

/// A split tab: the left side shows `left_path` with icons, the right side (active) shows
/// `right_path` as a list with its first item selected.
fn split_tab<'a>(
    cx: &'a mut TestAppContext,
    fs: Arc<FakeFs>,
    left_path: &str,
    right_path: &str,
) -> (
    Entity<Workspace>,
    Entity<Explorer>,
    Entity<Explorer>,
    &'a mut VisualTestContext,
) {
    let (ws, cx) = setup_workspace(cx, fs, left_path);
    let left = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &left, "left load", loaded(left_path));
    cx.simulate_resize(gpui::size(px(1700.), px(900.)));
    settle(cx);
    left.update(cx, |_, cx| cx.emit(ExplorerEvent::ToggleSplit));
    cx.run_until_parked();
    let right = ws.update(cx, |ws, _| ws.pane_views()[1].clone());
    wait_until(cx, &right, "right pane's first folder", |v| {
        v.model.as_ref().is_some_and(|m| m.complete)
    });
    right.update(cx, |e, cx| {
        e.navigate(PathBuf::from(right_path), NavKind::New, cx);
    });
    wait_until(cx, &right, "right load", loaded(right_path));
    left.update(cx, |v, cx| v.pick_icon_size(IconSize::LARGE, cx));
    right.update(cx, |v, cx| v.select_index(0, cx));
    settle(cx);
    (ws, left, right, cx)
}

/// The wheel over a text file scrolls it, and only it: the list behind stays put.
#[gpui::test]
fn wheel_scrolls_text_in_quick_look(cx: &mut TestAppContext) {
    let (view, cx) = long_text(cx);
    let list_before = view.update(cx, |v, _| v.list_scroll_for_test().y);
    wheel(cx, -5., Modifiers::none());
    let offset = view.update(cx, |v, _| v.look_scroll.offset().y);
    assert!(offset < px(0.), "the text should scroll, offset {offset:?}");
    assert_eq!(
        view.update(cx, |v, _| v.list_scroll_for_test().y),
        list_before,
        "the list scrolled behind Quick Look"
    );
}

/// Ctrl+wheel makes the text larger (it doesn't scroll it, and the list's icons stay as they
/// are); Ctrl+- and Ctrl+0 step back, and the zoom is dropped when Quick Look closes.
#[gpui::test]
fn ctrl_wheel_zooms_text_in_quick_look(cx: &mut TestAppContext) {
    let (view, cx) = long_text(cx);
    let tall = |cx: &mut VisualTestContext| view.update(cx, |v, _| v.look_scroll.max_offset().y);
    let before = tall(cx);
    let icons = view.update(cx, |v, _| v.icon_size);
    assert!((view.update(cx, |v, _| v.doc_zoom()) - 1.).abs() < f32::EPSILON);

    wheel(cx, 3., ctrl());
    wheel(cx, 3., ctrl());
    let zoom = view.update(cx, |v, _| v.doc_zoom());
    assert!(zoom > 1.2, "two notches in, zoom {zoom}");
    assert_eq!(view.update(cx, |v, _| v.look_scroll.offset().y), px(0.));
    assert!(tall(cx) > before, "larger text makes the page longer");
    assert_eq!(view.update(cx, |v, _| v.icon_size), icons);
    assert!(cx.debug_bounds("ql-doc-zoom").is_some(), "zoom chip shown");

    cx.simulate_keystrokes("ctrl--");
    assert!(view.update(cx, |v, _| v.doc_zoom()) < zoom);
    cx.simulate_keystrokes("ctrl-0");
    assert!((view.update(cx, |v, _| v.doc_zoom()) - 1.).abs() < f32::EPSILON);
    cx.run_until_parked();
    assert!(cx.debug_bounds("ql-doc-zoom").is_none(), "no chip at 100%");
    cx.simulate_keystrokes("ctrl-=");
    assert!(view.update(cx, |v, _| v.doc_zoom()) > 1.);

    // Esc and Space still close it; reopened, it starts at 100%.
    cx.simulate_keystrokes("escape");
    assert!(!view.update(cx, |v, _| v.quick_look));
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    cx.simulate_keystrokes("space");
    assert!(view.update(cx, |v, _| v.quick_look));
    assert!((view.update(cx, |v, _| v.doc_zoom()) - 1.).abs() < f32::EPSILON);
    cx.simulate_keystrokes("space");
    assert!(!view.update(cx, |v, _| v.quick_look));
}

/// Page and page count of the PDF on screen.
fn pdf_page(v: &Explorer) -> Option<u32> {
    match v.preview.as_ref().map(|p| &p.body) {
        Some(PreviewBody::Pdf(view)) if view.render.pages == 5 => Some(view.page),
        _ => None,
    }
}

/// On a PDF the wheel turns pages; zoomed in, it first scrolls the page, then turns to the next
/// one at its top.
#[gpui::test]
fn wheel_turns_pdf_pages_after_scrolling_them(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\p", vec![file("a.pdf", 100)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\p");
    wait_until(cx, &view, "load", loaded(r"C:\p"));
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    cx.simulate_keystrokes("down space");
    wait_until(cx, &view, "page 0", |v| pdf_page(v) == Some(0));
    cx.run_until_parked();

    wheel(cx, -3., Modifiers::none());
    wait_until(cx, &view, "page 1", |v| pdf_page(v) == Some(1));
    wheel(cx, 3., Modifiers::none());
    wait_until(cx, &view, "back to page 0", |v| pdf_page(v) == Some(0));

    // Zoomed in, the page is taller than the stage and is rendered for the larger box.
    let fitted = shell
        .pdf_renders
        .lock()
        .last()
        .map(|r| r.2)
        .expect("rendered");
    wheel(cx, 3., ctrl());
    wheel(cx, 3., ctrl());
    wheel(cx, 3., ctrl());
    // The larger render runs in the background.
    let rendered_larger = || {
        shell
            .pdf_renders
            .lock()
            .last()
            .is_some_and(|r| r.2.1 > fitted.1)
    };
    wait_until(cx, &view, "zoomed page rendered larger", |_| {
        rendered_larger()
    });
    assert_eq!(view.update(cx, |v, _| pdf_page(v)), Some(0));
    assert!(view.update(cx, |v, _| v.look_scroll.max_offset().y) > px(0.));

    wheel(cx, -1., Modifiers::none());
    assert!(
        view.update(cx, |v, _| v.look_scroll.offset().y) < px(0.),
        "the first notch scrolls the page"
    );
    assert_eq!(view.update(cx, |v, _| pdf_page(v)), Some(0));
    // Stop once the turn is asked for: the page renders in the background, and more notches
    // before it lands would scroll the new page.
    let turning_to = |v: &Explorer| match v.preview.as_ref().map(|p| &p.body) {
        Some(PreviewBody::Pdf(view)) => Some(view.turning_to()),
        _ => None,
    };
    for _ in 0..60 {
        if view.update(cx, |v, _| turning_to(v)) == Some(1) {
            break;
        }
        wheel(cx, -3., Modifiers::none());
    }
    wait_until(cx, &view, "page 1 after scrolling", |v| {
        pdf_page(v) == Some(1)
    });
    assert_eq!(
        view.update(cx, |v, _| v.look_scroll.offset().y),
        px(0.),
        "the next page starts at its top"
    );
}

/// Ctrl+wheel zooms a PDF page around the pointer: the page point under it stays where it was
/// instead of every step resetting the view to the page's top-left corner.
#[gpui::test]
fn ctrl_wheel_zooms_pdf_around_the_pointer(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\p", vec![file("a.pdf", 100)]);
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\p");
    wait_until(cx, &view, "load", loaded(r"C:\p"));
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    cx.simulate_keystrokes("down space");
    wait_until(cx, &view, "page 0", |v| pdf_page(v) == Some(0));
    cx.run_until_parked();

    let stage = cx.debug_bounds("ql-stage").expect("the stage is drawn");
    // A point inside the page, a third of the way in from its top-left corner.
    let (origin, page) = view
        .update(cx, |v, _| v.pdf_page_origin_for_test())
        .expect("a PDF page");
    let at = stage.origin + origin + point(page.width * 0.3, page.height * 0.3);
    let fraction = |cx: &mut VisualTestContext| {
        let (origin, page) = view
            .update(cx, |v, _| v.pdf_page_origin_for_test())
            .expect("a PDF page");
        let local = at - stage.origin;
        point(
            (local.x - origin.x) / page.width,
            (local.y - origin.y) / page.height,
        )
    };
    let before = fraction(cx);
    assert!(
        (before.x - 0.3).abs() < 0.01 && (before.y - 0.3).abs() < 0.01,
        "the page point under the pointer starts at {before:?}"
    );

    // Several notches in one go, until the page is wider and taller than the stage: keeping the
    // point under the pointer is only possible in a direction with room to scroll.
    wheel_at(cx, at, 21., ctrl());
    assert!(view.update(cx, |v, _| v.doc_zoom()) > 2.5);
    let after = fraction(cx);
    assert!(
        (after.x - before.x).abs() < 0.01 && (after.y - before.y).abs() < 0.01,
        "the page point under the pointer must stay: before {before:?}, after {after:?}"
    );
}

/// Split view: Ctrl+wheel over either side while Quick Look shows a PDF zooms the PDF and leaves
/// both lists' layouts and icon sizes alone; closing Quick Look gives Ctrl+wheel back to the list
/// under the pointer.
#[gpui::test]
fn split_ctrl_wheel_zooms_pdf_quick_look_without_zooming_lists(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\left",
        vec![file("a.txt", 10), file("b.txt", 10), file("c.txt", 10)],
    );
    fs.insert_dir(r"C:\right", vec![file("a.pdf", 100)]);
    let (_ws, left, right, cx) = split_tab(cx, fs, r"C:\left", r"C:\right");
    cx.simulate_keystrokes("space");
    wait_until(cx, &right, "pdf previewed", |v| pdf_page(v) == Some(0));
    settle(cx);
    assert!(right.update(cx, |v, _| v.quick_look));
    assert!(!left.update(cx, |v, _| v.quick_look));
    let left_before = layout(&left, cx);
    let right_before = layout(&right, cx);
    assert_eq!(left_before.0, ViewMode::Icons, "the left side shows icons");
    assert_eq!(
        right_before.0,
        ViewMode::Details,
        "the right side shows a list"
    );

    let stage = cx.debug_bounds("ql-stage").expect("Quick Look drawn");
    let left_list = left.update(cx, |v, _| v.list_bounds_for_test());
    wheel_at(cx, overlap_center(stage, left_list), 3., ctrl());
    let left_zoom = right.update(cx, |v, _| v.doc_zoom());
    assert!(
        left_zoom > 1.,
        "Ctrl+wheel over the other side zooms the PDF: {left_zoom}"
    );
    assert_eq!(layout(&left, cx), left_before, "the left layout stays");
    assert_eq!(layout(&right, cx), right_before, "the right layout stays");

    let stage = cx.debug_bounds("ql-stage").expect("Quick Look drawn");
    let right_list = right.update(cx, |v, _| v.list_bounds_for_test());
    wheel_at(cx, overlap_center(stage, right_list), 3., ctrl());
    let right_zoom = right.update(cx, |v, _| v.doc_zoom());
    assert!(
        right_zoom > left_zoom,
        "Ctrl+wheel over its own side zooms the PDF further: {left_zoom} -> {right_zoom}"
    );
    assert_eq!(layout(&left, cx), left_before, "the left layout stays");
    assert_eq!(layout(&right, cx), right_before, "the right layout stays");

    cx.simulate_keystrokes("escape");
    assert!(!right.update(cx, |v, _| v.quick_look));
    settle(cx);
    let list = left.update(cx, |v, _| v.list_bounds_for_test());
    wheel_at(cx, list.center(), 1., ctrl());
    assert_ne!(
        layout(&left, cx),
        left_before,
        "after closing, Ctrl+wheel zooms the list under the pointer again"
    );
    assert_eq!(layout(&right, cx), right_before, "the other list stays");
}

/// Split view: Ctrl+wheel over either side while Quick Look shows a picture zooms the picture and
/// leaves both lists' layouts and icon sizes alone.
#[gpui::test]
fn split_ctrl_wheel_zooms_image_quick_look_without_zooming_lists(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\left",
        vec![file("a.txt", 10), file("b.txt", 10), file("c.txt", 10)],
    );
    fs.insert_dir(r"C:\right", vec![file("sky.png", 100)]);
    fs.set_content(Path::new(r"C:\right\sky.png"), png_bytes(2400, 1600));
    let (_ws, left, right, cx) = split_tab(cx, fs, r"C:\left", r"C:\right");
    cx.simulate_keystrokes("space");
    wait_until(cx, &right, "picture previewed", |v| {
        matches!(
            v.preview.as_ref().map(|p| &p.body),
            Some(PreviewBody::Image { .. })
        )
    });
    settle(cx);
    let left_before = layout(&left, cx);
    let right_before = layout(&right, cx);
    let (on, fit_scale, _, _) = right.update(cx, |v, _| v.image_zoom_for_test());
    assert!(!on, "fit to the stage");

    let stage = cx.debug_bounds("ql-stage").expect("Quick Look drawn");
    let left_list = left.update(cx, |v, _| v.list_bounds_for_test());
    wheel_at(cx, overlap_center(stage, left_list), 3., ctrl());
    let (on, left_scale, _, _) = right.update(cx, |v, _| v.image_zoom_for_test());
    assert!(on, "Ctrl+wheel over the other side zooms the picture");
    assert!(left_scale > fit_scale, "scale {fit_scale} -> {left_scale}");
    assert_eq!(layout(&left, cx), left_before, "the left layout stays");
    assert_eq!(layout(&right, cx), right_before, "the right layout stays");

    let stage = cx.debug_bounds("ql-stage").expect("Quick Look drawn");
    let right_list = right.update(cx, |v, _| v.list_bounds_for_test());
    wheel_at(cx, overlap_center(stage, right_list), 3., ctrl());
    let (on, right_scale, _, _) = right.update(cx, |v, _| v.image_zoom_for_test());
    assert!(on);
    assert!(
        right_scale > left_scale,
        "Ctrl+wheel over its own side zooms the picture further: {left_scale} -> {right_scale}"
    );
    assert_eq!(layout(&left, cx), left_before, "the left layout stays");
    assert_eq!(layout(&right, cx), right_before, "the right layout stays");
}

/// A folder at `C:\pics` with one picture larger than Quick Look's stage at actual size (2400 ×
/// 1600 device pixels: 1200 × 800 at the test's 2× scale), and Quick Look open on it.
fn big_picture(cx: &mut TestAppContext) -> (Entity<Explorer>, &mut VisualTestContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\pics", vec![file("sky.png", 100)]);
    fs.set_content(Path::new(r"C:\pics\sky.png"), png_bytes(2400, 1600));
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\pics");
    wait_until(cx, &view, "load", loaded(r"C:\pics"));
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    cx.simulate_keystrokes("down space");
    wait_until(cx, &view, "picture previewed", |v| {
        matches!(
            v.preview.as_ref().map(|p| &p.body),
            Some(PreviewBody::Image { .. })
        )
    });
    cx.run_until_parked();
    (view, cx)
}

/// Where the picture may be dragged to: it can't be pulled off its edges, and one smaller than
/// the stage stays centered.
fn panned_to(pan: Pixels, by: Pixels, content: Pixels, view: Pixels) -> Pixels {
    if content > view {
        (pan + by).max(view - content).min(px(0.))
    } else {
        (view - content) / 2.
    }
}

/// Quick Look pictures: at fit a drag neither moves anything nor counts as a click; the click
/// switches to actual size, larger than the stage, and a drag then pans the picture to show its
/// other parts, without switching back to fit when the button is let go.
#[gpui::test]
fn dragging_pans_a_zoomed_image(cx: &mut TestAppContext) {
    let (view, cx) = big_picture(cx);
    let stage = cx
        .debug_bounds("ql-stage")
        .expect("Quick Look drawn")
        .center();

    // At fit the whole picture is in view: the drag leaves it where it is.
    let to = stage - point(px(80.), px(40.));
    cx.simulate_mouse_down(stage, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::none());
    cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
    let (on, _, pan, _) = view.update(cx, |v, _| v.image_zoom_for_test());
    assert!(
        !on,
        "a drag isn't a click: it doesn't switch to actual size"
    );
    assert_eq!(pan, point(px(0.), px(0.)));
    assert!(
        view.update(cx, |v, _| v.quick_look),
        "a drag inside the card doesn't dismiss Quick Look"
    );

    // A click switches to actual size (larger than the stage), centered on the click.
    cx.simulate_click(stage, Modifiers::none());
    cx.run_until_parked();
    let (on, _, before, view_size) = view.update(cx, |v, _| v.image_zoom_for_test());
    assert!(on, "the click switched to actual size");

    // Hold and drag: the picture follows the pointer.
    cx.simulate_mouse_down(stage, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::none());
    cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    let (on, _, after, _) = view.update(cx, |v, _| v.image_zoom_for_test());
    assert!(on, "letting go of a drag doesn't switch back to fit");
    let scale = cx.update(|window, _| window.scale_factor());
    let content = gpui::size(px(2400. / scale), px(1600. / scale));
    assert_eq!(
        after,
        point(
            panned_to(before.x, px(-80.), content.width, view_size.width),
            panned_to(before.y, px(-40.), content.height, view_size.height),
        ),
        "the picture followed the pointer, within its edges"
    );
    assert!(
        after.x < before.x && after.y < before.y,
        "the drag moved the picture: {} -> {}",
        before,
        after
    );
}

/// The picture menu's window, drawn, as the speed menu's is.
fn image_menu(cx: &mut VisualTestContext) -> VisualTestContext {
    let popups = cx.update(|_, cx| crate::popup::open_popups(cx));
    assert_eq!(popups.len(), 1, "the picture menu is a window of its own");
    let mut menu = VisualTestContext::from_window(popups[0].into(), &cx.cx);
    menu.update(|window, _| window.refresh());
    menu.run_until_parked();
    menu
}

/// A right-click on Quick Look's picture opens the Copy menu; its row puts the picture on the
/// clipboard as PNG (the platform writer adds the CF_DIB Excel pastes from).
#[gpui::test]
fn right_click_copies_the_picture(cx: &mut TestAppContext) {
    let (view, cx) = big_picture(cx);
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let stage = cx
        .debug_bounds("ql-stage")
        .expect("Quick Look drawn")
        .center();
    cx.simulate_mouse_down(stage, MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(stage, MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    assert!(
        view.update(cx, |v, _| v.image_copy_menu_open_for_test()),
        "the right-click opened the copy menu"
    );

    let mut menu = image_menu(cx);
    let row = menu.debug_bounds("ql-image-copy").expect("the copy row");
    menu.simulate_click(row.center(), Modifiers::none());
    cx.run_until_parked();

    let image = cx
        .update(|_, cx| {
            cx.read_from_clipboard().and_then(|item| {
                item.entries.into_iter().find_map(|entry| match entry {
                    gpui::ClipboardEntry::Image(image) => Some(image),
                    _ => None,
                })
            })
        })
        .expect("the picture on the clipboard");
    assert_eq!(image.format, gpui::ImageFormat::Png);
    let decoded = image::load_from_memory(&image.bytes).expect("PNG bytes");
    assert_eq!(decoded.width(), 1600, "the preview's width");
    assert!(
        (1000..=1100).contains(&decoded.height()),
        "the preview's height, got {}",
        decoded.height()
    );
    assert_eq!(
        decoded.to_rgb8().get_pixel(0, 0).0,
        [200, 30, 30],
        "the preview's colour, channels not swapped"
    );

    assert!(!view.update(cx, |v, _| v.image_copy_menu_open_for_test()));
    assert!(view.update(cx, |v, _| v.quick_look), "the card stays");
    assert!(
        cx.update(|_, cx| crate::popup::open_popups(cx)).is_empty(),
        "choosing takes the menu's window with it"
    );
}

/// Esc closes the picture menu and leaves Quick Look open; the next Esc closes Quick Look.
#[gpui::test]
fn escape_closes_the_picture_menu_first(cx: &mut TestAppContext) {
    let (view, cx) = big_picture(cx);
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let stage = cx
        .debug_bounds("ql-stage")
        .expect("Quick Look drawn")
        .center();
    cx.simulate_mouse_down(stage, MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(stage, MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    assert!(view.update(cx, |v, _| v.image_copy_menu_open_for_test()));

    cx.simulate_keystrokes("escape");
    assert!(!view.update(cx, |v, _| v.image_copy_menu_open_for_test()));
    assert!(view.update(cx, |v, _| v.quick_look), "Quick Look stays");
    assert!(cx.update(|_, cx| crate::popup::open_popups(cx)).is_empty());

    cx.simulate_keystrokes("escape");
    assert!(
        !view.update(cx, |v, _| v.quick_look),
        "the next Esc closes Quick Look"
    );
}

/// Quick Look PDFs zoomed past fitting: holding the button and dragging pans the page, stopping
/// at its edges, and a drag doesn't turn the page.
#[gpui::test]
fn dragging_pans_a_zoomed_pdf(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\p", vec![file("a.pdf", 100)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\p");
    wait_until(cx, &view, "load", loaded(r"C:\p"));
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    cx.simulate_keystrokes("down space");
    wait_until(cx, &view, "page 0", |v| pdf_page(v) == Some(0));
    cx.run_until_parked();

    // At fit the page is all in view: a drag doesn't move it.
    let stage = cx
        .debug_bounds("ql-stage")
        .expect("Quick Look drawn")
        .center();
    let up = stage - point(px(0.), px(100.));
    cx.simulate_mouse_down(stage, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(up, Some(MouseButton::Left), Modifiers::none());
    cx.simulate_mouse_up(up, MouseButton::Left, Modifiers::none());
    assert_eq!(
        view.update(cx, |v, _| v.look_scroll.offset()),
        point(px(0.), px(0.))
    );

    // Zoomed in, the page is taller than the stage: dragging it up shows its lower part. The
    // wheel aimed at the stage's center panned the page to keep that point; start from the top.
    wheel(cx, 3., ctrl());
    wheel(cx, 3., ctrl());
    wheel(cx, 3., ctrl());
    let max = view.update(cx, |v, _| v.look_scroll.max_offset());
    assert!(max.y > px(0.), "the page should be scrollable, max {max:?}");
    view.update(cx, |v, _| {
        v.look_scroll.set_offset(point(px(0.), px(0.)));
    });
    cx.run_until_parked();

    cx.simulate_mouse_down(stage, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(up, Some(MouseButton::Left), Modifiers::none());
    cx.simulate_mouse_up(up, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    let after = view.update(cx, |v, _| v.look_scroll.offset());
    assert_eq!(after.y, px(-100.).max(-max.y), "the page followed the drag");
    assert_eq!(
        view.update(cx, |v, _| pdf_page(v)),
        Some(0),
        "a drag doesn't turn the page"
    );
    assert!(
        view.update(cx, |v, _| v.quick_look),
        "a drag inside the card doesn't dismiss Quick Look"
    );

    // Dragging back past the top stops at the top.
    let down = up + point(px(0.), px(140.));
    cx.simulate_mouse_down(up, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(down, Some(MouseButton::Left), Modifiers::none());
    cx.simulate_mouse_up(down, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    assert_eq!(
        view.update(cx, |v, _| v.look_scroll.offset().y),
        px(0.),
        "the page can't be dragged past its top"
    );
}

/// A click on the footer hint `id`, once it is drawn.
fn click_hint(cx: &mut VisualTestContext, id: &'static str) {
    cx.run_until_parked();
    let bounds = cx
        .debug_bounds(id)
        .unwrap_or_else(|| panic!("{id} should be drawn"));
    cx.simulate_click(bounds.center(), Modifiers::none());
    cx.run_until_parked();
}

/// A folder of two text files and a subfolder, in a window with room for the hints.
fn hints_folder(cx: &mut TestAppContext) -> (Entity<Explorer>, &mut VisualTestContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\q",
        vec![dir("sub"), file("a.txt", 5), file("b.txt", 5)],
    );
    fs.insert_dir(r"C:\q\sub", vec![file("inner.txt", 1)]);
    fs.set_content(Path::new(r"C:\q\a.txt"), b"hello".to_vec());
    fs.set_content(Path::new(r"C:\q\b.txt"), b"world".to_vec());
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\q");
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    wait_until(cx, &view, "load", loaded(r"C:\q"));
    (view, cx)
}

fn showing(name: &'static str) -> impl Fn(&Explorer) -> bool {
    move |v: &Explorer| {
        v.preview
            .as_ref()
            .is_some_and(|p| p.entry.name.as_ref() == name)
    }
}

/// The footer's hints are buttons: they step the list and open, "previous" is disabled on the
/// first item, and the keys keep working after a click.
#[gpui::test]
fn footer_hints_step_and_open(cx: &mut TestAppContext) {
    let (view, cx) = hints_folder(cx);
    cx.simulate_keystrokes("down space");
    wait_until(cx, &view, "the folder's preview", showing("sub"));
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("ql-hint-open").is_some(),
        "the hints are drawn"
    );

    // The first item: "previous" is drawn, dimmed, and does nothing.
    click_hint(cx, "ql-hint-prev");
    assert_eq!(view.update(cx, |v, _| selected_names(v)), ["sub"]);
    assert!(view.update(cx, |v, _| v.quick_look));

    click_hint(cx, "ql-hint-next");
    wait_until(cx, &view, "the next file", showing("a.txt"));
    assert_eq!(view.update(cx, |v, _| selected_names(v)), ["a.txt"]);
    assert!(
        view.update(cx, |v, _| v.quick_look),
        "a hint click doesn't dismiss the card"
    );

    click_hint(cx, "ql-hint-prev");
    wait_until(cx, &view, "back to the folder", showing("sub"));

    // The keys still work after clicks.
    cx.simulate_keystrokes("down");
    wait_until(cx, &view, "down still steps", showing("a.txt"));
    cx.simulate_keystrokes("up");
    wait_until(cx, &view, "up still steps", showing("sub"));

    // "open" enters the folder and Quick Look closes.
    click_hint(cx, "ql-hint-open");
    wait_until(cx, &view, "entered", loaded(r"C:\q\sub"));
    assert!(!view.update(cx, |v, _| v.quick_look));
}

/// "close" is a button too: it closes Quick Look, and Space and Esc still open and close it.
#[gpui::test]
fn footer_hint_close_closes_quick_look(cx: &mut TestAppContext) {
    let (view, cx) = hints_folder(cx);
    cx.simulate_keystrokes("down space");
    wait_until(cx, &view, "the folder's preview", showing("sub"));
    click_hint(cx, "ql-hint-close");
    assert!(!view.update(cx, |v, _| v.quick_look));
    cx.simulate_keystrokes("space");
    assert!(view.update(cx, |v, _| v.quick_look), "Space still opens it");
    cx.simulate_keystrokes("escape");
    assert!(!view.update(cx, |v, _| v.quick_look), "Esc still closes it");
}

/// The hints stop left of the position, and a card too narrow for them draws none.
#[gpui::test]
fn footer_hints_fit_beside_the_position(cx: &mut TestAppContext) {
    let (view, cx) = hints_folder(cx);
    cx.simulate_keystrokes("down space");
    wait_until(cx, &view, "the folder's preview", showing("sub"));
    cx.run_until_parked();
    let hints = cx
        .debug_bounds("ql-hint-close")
        .expect("the last hint is drawn")
        .right();
    let steps = cx
        .debug_bounds("ql-prev-item")
        .expect("the step button is drawn")
        .left();
    assert!(
        hints <= steps,
        "the hints end at {hints:?}, the position starts at {steps:?}"
    );

    // Narrower than the hints' minimum: none are drawn, the step buttons keep their room.
    cx.simulate_resize(gpui::size(px(700.), px(800.)));
    cx.run_until_parked();
    assert!(cx.debug_bounds("ql-hints").is_none(), "no hints");
    assert!(cx.debug_bounds("ql-prev-item").is_some(), "still the steps");

    // The narrowest card that shows them: the card is `look_hints_min_w()` wide here, and the
    // hints still stop short of the position.
    cx.simulate_resize(gpui::size(px(728.), px(800.)));
    cx.run_until_parked();
    let hints = cx
        .debug_bounds("ql-hint-close")
        .expect("the hints are drawn at the minimum width")
        .right();
    let steps = cx
        .debug_bounds("ql-prev-item")
        .expect("the step button is drawn")
        .left();
    assert!(
        hints <= steps,
        "no clipping at the minimum: {hints:?} / {steps:?}"
    );
}

/// A multi-page PDF's page hints turn pages, both ways.
#[gpui::test]
fn footer_hints_turn_pdf_pages(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\p", vec![file("a.pdf", 100)]);
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\p");
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    wait_until(cx, &view, "load", loaded(r"C:\p"));
    cx.simulate_keystrokes("down space");
    wait_until(cx, &view, "the first page", |v| pdf_page(v) == Some(0));

    click_hint(cx, "ql-hint-page-next");
    wait_until(cx, &view, "the second page", |v| pdf_page(v) == Some(1));
    click_hint(cx, "ql-hint-page-prev");
    wait_until(cx, &view, "the first page again", |v| {
        pdf_page(v) == Some(0)
    });
    assert!(view.update(cx, |v, _| v.quick_look));
}

/// The picture on screen: displayed size and quarter turns.
fn image_state(v: &Explorer) -> Option<(u32, u32, u8)> {
    match v.preview.as_ref().map(|p| &p.body) {
        Some(PreviewBody::Image {
            width,
            height,
            rotation,
            ..
        }) => Some((*width, *height, *rotation)),
        _ => None,
    }
}

/// A one-picture folder in Quick Look.
fn picture(cx: &mut TestAppContext) -> (Entity<Explorer>, &mut VisualTestContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\art", vec![file("logo.svg", 120)]);
    fs.set_content(
        Path::new(r"C:\art\logo.svg"),
        br#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10"><rect width="20" height="10" fill="red"/></svg>"#.to_vec(),
    );
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\art");
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    wait_until(cx, &view, "load", loaded(r"C:\art"));
    cx.simulate_keystrokes("down space");
    wait_until(cx, &view, "the picture", |v| {
        image_state(v) == Some((1600, 800, 0))
    });
    cx.run_until_parked();
    (view, cx)
}

/// Ctrl+Shift++ and Ctrl+Shift+- turn the picture; Ctrl+= / Ctrl+- still zoom the text preview.
#[gpui::test]
fn ctrl_shift_turns_the_picture(cx: &mut TestAppContext) {
    let (view, cx) = picture(cx);

    cx.simulate_keystrokes("ctrl-shift-=");
    assert_eq!(view.update(cx, |v, _| image_state(v)), Some((800, 1600, 1)));
    // The footer button runs the same turn: and the keys still work after a click.
    click_hint(cx, "ql-hint-rotate-left");
    assert_eq!(view.update(cx, |v, _| image_state(v)), Some((1600, 800, 0)));
    cx.simulate_keystrokes("ctrl-shift-=");
    cx.simulate_keystrokes("ctrl-shift-=");
    assert_eq!(view.update(cx, |v, _| image_state(v)), Some((1600, 800, 2)));
    // The dimensions line still reports the file's own size.
    let meta = view.update(cx, |v, _| v.look_meta_for_test());
    assert!(meta.contains("1600 × 800"), "meta: {meta}");
}

/// A PDF page turns a quarter turn each press; turning pages keeps the rotation.
#[gpui::test]
fn ctrl_shift_turns_the_pdf_and_page_turns_keep_it(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\p", vec![file("a.pdf", 100)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\p");
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    wait_until(cx, &view, "load", loaded(r"C:\p"));
    cx.simulate_keystrokes("down space");
    wait_until(cx, &view, "page 0", |v| pdf_page(v) == Some(0));
    assert!(shell.pdf_rotations.lock().last() == Some(&0));
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("ql-hint-rotate-right").is_some(),
        "a PDF shows the rotate hints when they fit"
    );

    cx.simulate_keystrokes("ctrl-shift-=");
    assert_eq!(
        view.update(cx, |v, _| v.pdf_rotate_for_test()),
        1,
        "clock-wise is one quarter"
    );
    wait_until(cx, &view, "turned page", |_| {
        shell.pdf_rotations.lock().last() == Some(&1)
    });

    // A page turn keeps the rotation.
    wheel(cx, -3., Modifiers::none());
    wait_until(cx, &view, "page 1", |v| pdf_page(v) == Some(1));
    assert_eq!(view.update(cx, |v, _| v.pdf_rotate_for_test()), 1);

    cx.simulate_keystrokes("ctrl-shift--");
    assert_eq!(view.update(cx, |v, _| v.pdf_rotate_for_test()), 0);
    cx.simulate_keystrokes("ctrl-shift--");
    assert_eq!(
        view.update(cx, |v, _| v.pdf_rotate_for_test()),
        3,
        "counter-clockwise wraps to three quarters"
    );
    assert!(view.update(cx, |v, _| v.quick_look));
}

/// The shapes Windows actually delivers for the rotate keys. The main keyboard clears Shift and
/// sends `+` / `_` (Ctrl++ / Ctrl+_); the numeric keypad keeps Shift down and sends `+` / `-`
/// (Ctrl+Shift++ / Ctrl+Shift+-). Every one of them turns the picture.
#[gpui::test]
fn windows_rotate_key_shapes_turn_the_picture(cx: &mut TestAppContext) {
    let (view, cx) = picture(cx);

    for (keys, expected) in [
        ("ctrl-+", (800, 1600, 1)),
        ("ctrl-_", (1600, 800, 0)),
        ("ctrl-shift-+", (800, 1600, 1)),
        ("ctrl-shift--", (1600, 800, 0)),
    ] {
        cx.simulate_keystrokes(keys);
        assert_eq!(
            view.update(cx, |v, _| image_state(v)),
            Some(expected),
            "after {keys}"
        );
    }
}

/// The same Windows key shapes on a PDF page.
#[gpui::test]
fn windows_rotate_key_shapes_turn_the_pdf(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\p", vec![file("a.pdf", 100)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\p");
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    wait_until(cx, &view, "load", loaded(r"C:\p"));
    cx.simulate_keystrokes("down space");
    wait_until(cx, &view, "page 0", |v| pdf_page(v) == Some(0));

    for (keys, expected) in [
        ("ctrl-+", 1),
        ("ctrl-_", 0),
        ("ctrl-shift-+", 1),
        ("ctrl-shift--", 0),
    ] {
        cx.simulate_keystrokes(keys);
        assert_eq!(
            view.update(cx, |v, _| v.pdf_rotate_for_test()),
            expected,
            "after {keys}"
        );
    }
}

/// A PDF zooms past 300 %: the ladder ends at 800 %, and what is on screen comes from a window
/// render of that part of the page, not from one whole-page bitmap stretched.
#[gpui::test]
fn pdf_zoom_goes_past_300_percent(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\p", vec![file("a.pdf", 100)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\p");
    wait_until(cx, &view, "load", loaded(r"C:\p"));
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    cx.simulate_keystrokes("down space");
    wait_until(cx, &view, "page 0", |v| pdf_page(v) == Some(0));
    cx.run_until_parked();

    for _ in 0..12 {
        cx.simulate_keystrokes("ctrl-=");
    }
    assert_eq!(
        format!("{:.0}%", view.update(cx, |v, _| v.doc_zoom()) * 100.),
        "800%",
        "the PDF ladder ends at 800 %"
    );
    assert!(
        cx.debug_bounds("ql-doc-zoom").is_some(),
        "the chip shows it"
    );

    let windows = || shell.pdf_windows.lock().clone();
    wait_until(cx, &view, "a window of the 800 % page", |v| {
        v.pdf_crop_for_test().is_some_and(|(page, box_, window)| {
            page == 0
                && Some(box_) == v.pdf_sheet_box_for_test()
                && (window[2] < box_.0 || window[3] < box_.1)
        })
    });
    let windows_seen = windows();
    assert!(
        windows_seen
            .iter()
            .any(|(_, page, _, window, rotate)| *page == 0
                && *rotate == 0
                && window[2] >= 1
                && window[3] >= 1
                && window[2] <= 8192
                && window[3] <= 8192),
        "a window of page 0, unrotated and within the page budget"
    );
    let (_, box_, window) = view
        .update(cx, |v, _| v.pdf_crop_for_test())
        .expect("the window on screen");
    let sheet = view
        .update(cx, |v, _| v.pdf_sheet_box_for_test())
        .expect("the page's box");
    assert_eq!(
        box_, sheet,
        "the window is laid out in the page's own box, not the wider stage box"
    );
    assert!(
        window[0] + window[2] <= box_.0 && window[1] + window[3] <= box_.1,
        "the window stays inside the page"
    );
    assert!(
        window[2] < box_.0 || window[3] < box_.1,
        "a window of the page, not the whole page"
    );

    let count = windows().len();
    cx.run_until_parked();
    assert_eq!(
        windows().len(),
        count,
        "nothing is asked for while the window covers the stage"
    );
}

/// A page turn under a deep zoom drops the old window; the next one is of the new page.
#[gpui::test]
fn turning_a_page_drops_the_zoomed_window(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\p", vec![file("a.pdf", 100)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\p");
    wait_until(cx, &view, "load", loaded(r"C:\p"));
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    cx.simulate_keystrokes("down space");
    wait_until(cx, &view, "page 0", |v| pdf_page(v) == Some(0));
    cx.run_until_parked();

    for _ in 0..12 {
        cx.simulate_keystrokes("ctrl-=");
    }
    wait_until(cx, &view, "a window of page 0", |v| {
        v.pdf_crop_for_test().is_some_and(|(page, _, _)| page == 0)
    });

    cx.simulate_keystrokes("pagedown");
    wait_until(cx, &view, "page 1", |v| pdf_page(v) == Some(1));
    assert_ne!(
        view.update(cx, |v, _| v.pdf_crop_for_test())
            .map(|(page, _, _)| page),
        Some(0),
        "the old page's window is gone"
    );
    wait_until(cx, &view, "a window of page 1", |_| {
        shell
            .pdf_windows
            .lock()
            .last()
            .is_some_and(|window| window.1 == 1)
    });
}

/// Text and Markdown keep their own ladder: 300 % is the end of it.
#[gpui::test]
fn text_zoom_stops_at_300_percent(cx: &mut TestAppContext) {
    let (view, cx) = long_text(cx);
    for _ in 0..12 {
        cx.simulate_keystrokes("ctrl-=");
    }
    assert_eq!(
        view.update(cx, |v, _| v.doc_zoom()),
        3.0,
        "text stops at 300 %"
    );
}

/// Space on a `.jsonl` file shows its events as text, with the JSON coloring, instead of the
/// empty card unknown extensions get.
#[gpui::test]
fn space_previews_a_jsonl_file_as_text(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\j", vec![file("events.jsonl", 100)]);
    let events = "{\"t_ms\":1118,\"type\":\"down\"}\n{\"t_ms\":1190,\"type\":\"up\"}";
    fs.set_content(Path::new(r"C:\j\events.jsonl"), events.as_bytes().to_vec());
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\j");
    wait_until(cx, &view, "load", loaded(r"C:\j"));
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    cx.simulate_keystrokes("down space");
    wait_until(cx, &view, "jsonl text", |v| {
        matches!(
            v.preview.as_ref().map(|p| &p.body),
            Some(PreviewBody::Text { .. })
        )
    });
    cx.run_until_parked();
    let lines = view.update(cx, |v, _| match v.preview.as_ref().map(|p| &p.body) {
        Some(PreviewBody::Text { doc, .. }) => {
            (doc.count(), doc.line_for_test(0), doc.line_for_test(1))
        }
        _ => (0, None, None),
    });
    assert!(lines.0 >= 2, "both events are lines: {lines:?}");
    assert_eq!(
        lines.1.as_deref(),
        Some("{\"t_ms\":1118,\"type\":\"down\"}"),
        "{lines:?}"
    );
    assert_eq!(
        lines.2.as_deref(),
        Some("{\"t_ms\":1190,\"type\":\"up\"}"),
        "{lines:?}"
    );
}

/// A CAD drawing in Quick Look, zoomed past fitting: a sharp window of the drawing is rendered
/// from its own geometry, smaller than and inside the whole-sheet bitmap.
#[gpui::test]
fn zooming_a_cad_drawing_renders_a_sharp_window(cx: &mut TestAppContext) {
    let dxf = "\
0\nSECTION\n2\nENTITIES\n\
0\nLINE\n8\n0\n10\n0\n20\n0\n30\n0\n11\n800\n21\n0\n31\n0\n\
0\nLINE\n8\n0\n10\n800\n20\n0\n30\n0\n11\n800\n21\n500\n31\n0\n\
0\nLINE\n8\n0\n10\n800\n20\n500\n30\n0\n11\n0\n21\n500\n31\n0\n\
0\nLINE\n8\n0\n10\n0\n20\n500\n30\n0\n11\n0\n21\n0\n31\n0\n\
0\nTEXT\n8\n0\n10\n40\n20\n60\n30\n0\n40\n20\n1\nPLAN\n\
0\nENDSEC\n0\nEOF\n"
        .as_bytes()
        .to_vec();
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\cad", vec![file("plan.dxf", dxf.len() as u64)]);
    fs.set_content(Path::new(r"C:\cad\plan.dxf"), dxf);
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\cad");
    wait_until(cx, &view, "load", loaded(r"C:\cad"));
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    cx.simulate_keystrokes("down space");
    wait_until(cx, &view, "drawing previewed", |v| {
        matches!(
            v.preview.as_ref().map(|p| &p.body),
            Some(PreviewBody::Image { cad: Some(_), .. })
        )
    });
    cx.run_until_parked();

    let stage = cx
        .debug_bounds("ql-stage")
        .expect("Quick Look drawn")
        .center();
    cx.simulate_click(stage, Modifiers::none());
    cx.run_until_parked();
    wheel_at(cx, stage, 12., Modifiers::none());
    wait_until(cx, &view, "sharp window", |v| {
        v.cad_crop_for_test().is_some()
    });

    let (base, window) = view
        .update(cx, |v, _| v.cad_crop_for_test())
        .expect("a window");
    assert!(
        window[2] < base.0 && window[3] < base.1,
        "a window of the sheet, not the whole sheet: {window:?} in {base:?}"
    );
    assert!(
        window[0] + window[2] <= base.0 && window[1] + window[3] <= base.1,
        "inside the sheet: {window:?} in {base:?}"
    );

    // The window is laid over the bitmap, at the bitmap pixels it covers, so the two line up
    // no matter where the picture was panned.
    cx.run_until_parked();
    let (_, zoom, pan, _) = view.update(cx, |v, _| v.image_zoom_for_test());
    let factor = cx.update(|window, _| window.scale_factor());
    let stage = cx.debug_bounds("ql-image").expect("image stage drawn");
    let k = zoom / factor;
    let bounds = cx.debug_bounds("ql-cad-window").expect("window drawn");
    let expect_origin =
        stage.origin + pan + point(px(window[0] as f32 * k), px(window[1] as f32 * k));
    let expect_size = gpui::size(px(window[2] as f32 * k), px(window[3] as f32 * k));
    assert!(
        (f32::from(bounds.origin.x) - f32::from(expect_origin.x)).abs() <= 1.5
            && (f32::from(bounds.origin.y) - f32::from(expect_origin.y)).abs() <= 1.5,
        "the window sits on the bitmap: {:?} vs {:?}",
        bounds.origin,
        expect_origin
    );
    assert!(
        (f32::from(bounds.size.width) - f32::from(expect_size.width)).abs() <= 1.5
            && (f32::from(bounds.size.height) - f32::from(expect_size.height)).abs() <= 1.5,
        "the window is at the bitmap's size: {:?} vs {:?}",
        bounds.size,
        expect_size
    );
}
