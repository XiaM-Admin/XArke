//! GPUI tests for Quick Look's text: selecting with Ctrl+A or a drag, copying, finding, and
//! editing in place with save.

use super::*;
use crate::explorer::PreviewBody;
use crate::explorer::take_decor_for_test;
use gpui::{EntityInputHandler, Modifiers, MouseButton, px};

/// Quick Look open on `a.txt` in `C:\q`, holding `body`.
fn text_look<'a>(
    cx: &'a mut TestAppContext,
    body: &str,
) -> (Entity<Explorer>, &'a mut VisualTestContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\q", vec![file("a.txt", body.len() as u64)]);
    fs.set_content(Path::new(r"C:\q\a.txt"), body.as_bytes().to_vec());
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\q");
    wait_until(cx, &view, "load", loaded(r"C:\q"));
    cx.simulate_keystrokes("down space");
    wait_until(cx, &view, "the text", |v| {
        v.preview.as_ref().is_some_and(|p| p.body.text().is_some())
    });
    cx.run_until_parked();
    (view, cx)
}

/// Quick Look open on `a.md` in `C:\q`, holding `bytes` and showing its rendered page.
fn markdown_look<'a>(
    cx: &'a mut TestAppContext,
    bytes: &[u8],
) -> (Entity<Explorer>, &'a mut VisualTestContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\q", vec![file("a.md", bytes.len() as u64)]);
    fs.set_content(Path::new(r"C:\q\a.md"), bytes.to_vec());
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\q");
    wait_until(cx, &view, "load", loaded(r"C:\q"));
    cx.simulate_keystrokes("down space");
    wait_until(cx, &view, "the page", |v| {
        matches!(
            v.preview.as_ref().map(|p| &p.body),
            Some(PreviewBody::Markdown { .. })
        )
    });
    cx.run_until_parked();
    (view, cx)
}

/// The clipboard's text.
fn copied(cx: &mut VisualTestContext) -> Option<String> {
    cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()))
}

/// The edit buffer's whole text, once every line is in memory.
fn buffer(v: &Explorer) -> Option<String> {
    match &v.preview.as_ref()?.body {
        PreviewBody::Text { doc, .. } => doc.all_text(),
        PreviewBody::Markdown { text, .. } => text.all_text(),
        _ => None,
    }
}

/// The bytes the file holds now (read off the UI thread, as the app does).
fn saved(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> Vec<u8> {
    saved_named(view, cx, "a.txt")
}

/// [`saved`] for a preview that isn't `a.txt`.
fn saved_named(view: &Entity<Explorer>, cx: &mut VisualTestContext, name: &str) -> Vec<u8> {
    let fs = view.update(cx, |v, _| Arc::clone(&v.services.fs));
    let name = name.to_owned();
    std::thread::spawn(move || {
        use std::io::Read as _;
        let mut file = fs
            .open_sequential(Path::new(&format!(r"C:\q\{name}")))
            .unwrap();
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).unwrap();
        bytes
    })
    .join()
    .unwrap()
}

#[gpui::test]
fn ctrl_a_selects_the_text_and_ctrl_c_copies_it(cx: &mut TestAppContext) {
    let (view, cx) = text_look(cx, "hello\nworld");
    assert!(!view.update(cx, |v, _| v.text_has_selection()));
    cx.simulate_keystrokes("ctrl-a");
    assert!(view.update(cx, |v, _| v.text_has_selection()));
    cx.simulate_keystrokes("ctrl-c");
    assert!(
        view.update(cx, |v, _| v.quick_look),
        "Quick Look stays open"
    );
    assert_eq!(copied(cx).as_deref(), Some("hello\r\nworld"));
    // Esc clears the selection first; the card stays until the next Esc.
    cx.simulate_keystrokes("escape");
    assert!(!view.update(cx, |v, _| v.text_has_selection()));
    assert!(view.update(cx, |v, _| v.quick_look));
    cx.simulate_keystrokes("escape");
    assert!(!view.update(cx, |v, _| v.quick_look));
}

#[gpui::test]
fn the_selection_is_painted_over_the_text(cx: &mut TestAppContext) {
    let (_view, cx) = text_look(cx, "hello\nworld");
    take_decor_for_test();
    cx.simulate_keystrokes("ctrl-a");
    cx.run_until_parked();
    let text = cx.debug_bounds("preview-text").expect("text drawn");
    let (quads, x, y) = take_decor_for_test();
    assert!(quads > 0, "the selection draws quads");
    assert!(
        x >= f32::from(text.left()) && x < f32::from(text.right()),
        "the selection starts at the text, not the window: x {x} in {text:?}"
    );
    assert!(
        y >= f32::from(text.top()) && y < f32::from(text.bottom()),
        "the selection sits in the text, not the window: y {y} in {text:?}"
    );
}

#[gpui::test]
fn dragging_over_the_text_selects_it(cx: &mut TestAppContext) {
    let (view, cx) = text_look(cx, "alpha beta\ngamma delta");
    let text = cx.debug_bounds("preview-text").expect("the text drawn");
    let from = text.origin + gpui::point(px(70.), px(14.));
    let to = text.origin + gpui::point(px(210.), px(40.));
    cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::none());
    cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    assert!(view.update(cx, |v, _| v.text_has_selection()));
    cx.simulate_keystrokes("ctrl-c");
    let copied = copied(cx).expect("the selection on the clipboard");
    assert!(!copied.is_empty());
    assert!(
        "alpha beta".contains(copied.lines().next().unwrap_or("")),
        "the first line of the selection: {copied:?}"
    );
}

#[gpui::test]
fn clicking_a_line_while_scrolled_keeps_the_text_in_place(cx: &mut TestAppContext) {
    let body: String = (0..100).map(|ix| format!("line {ix:03}\n")).collect();
    let (view, cx) = text_look(cx, &body);
    // Down far enough that line 6 sits inside the top margin of the view.
    view.update(cx, |v, _| {
        v.look_scroll.set_offset(gpui::point(px(0.), px(-100.)))
    });
    cx.run_until_parked();
    let line = cx.debug_bounds("preview-line-6").expect("line 6 drawn");
    // Debug bounds are content coordinates; the view is scrolled down 100 px, so the row sits
    // 100 px higher on screen.
    let at =
        line.origin - gpui::point(px(0.), px(100.)) + gpui::point(px(90.), line.size.height / 2.);
    cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    let (head, y) = view.update(cx, |v, _| {
        (
            v.look_text_sel.map(|sel| sel.head.line),
            f32::from(v.look_scroll.offset().y),
        )
    });
    assert_eq!(head, Some(6), "the click lands on the line under it");
    assert!(
        y < -50.,
        "the view stays where it was, not back at the top (offset {y})"
    );
}

#[gpui::test]
fn ctrl_f_finds_in_the_text_and_escape_closes_the_bar(cx: &mut TestAppContext) {
    let (view, cx) = text_look(cx, "alpha beta\ngamma beta");
    cx.simulate_keystrokes("ctrl-f");
    assert!(view.update(cx, |v, _| v.text_find.is_some()));
    cx.simulate_keystrokes("b e t a");
    wait_until(cx, &view, "the hits", |v| {
        v.text_find.as_ref().is_some_and(|f| f.hits.len() == 2)
    });
    // The first hit is selected; Enter steps to the next.
    let first = view.update(cx, |v, _| v.look_text_sel);
    assert_eq!(first.map(|sel| sel.head.line), Some(0));
    cx.simulate_keystrokes("enter");
    let second = view.update(cx, |v, _| v.look_text_sel);
    assert_eq!(second.map(|sel| sel.head.line), Some(1));
    // Esc closes the bar, not the card.
    cx.simulate_keystrokes("escape");
    assert!(view.update(cx, |v, _| v.text_find.is_none()));
    assert!(view.update(cx, |v, _| v.quick_look));
}

#[gpui::test]
fn ctrl_e_edits_the_text_and_ctrl_s_saves_it(cx: &mut TestAppContext) {
    let (view, cx) = text_look(cx, "one\ntwo");
    cx.simulate_keystrokes("ctrl-e");
    assert!(view.update(cx, |v, _| v.look_text_edit));
    // Typed text goes to the caret (line 0, column 0): "X" and a new line.
    cx.simulate_keystrokes("x enter");
    assert_eq!(
        view.update(cx, |v, _| buffer(v)).as_deref(),
        Some("x\none\ntwo")
    );
    cx.simulate_keystrokes("ctrl-s");
    wait_until(cx, &view, "the save", |v| !v.look_text_saving);
    assert_eq!(saved(&view, cx), b"x\none\ntwo".to_vec());
    assert!(
        view.update(cx, |v, _| v.notice.is_some()),
        "a toast says so"
    );
}

#[gpui::test]
fn deleting_and_undoing_in_the_editor(cx: &mut TestAppContext) {
    let (view, cx) = text_look(cx, "abc");
    cx.simulate_keystrokes("ctrl-e");
    cx.simulate_keystrokes("delete");
    assert_eq!(view.update(cx, |v, _| buffer(v)).as_deref(), Some("bc"));
    cx.simulate_keystrokes("ctrl-z");
    assert_eq!(view.update(cx, |v, _| buffer(v)).as_deref(), Some("abc"));
    cx.simulate_keystrokes("ctrl-y");
    assert_eq!(view.update(cx, |v, _| buffer(v)).as_deref(), Some("bc"));
}

#[gpui::test]
fn closing_with_unsaved_text_asks_first(cx: &mut TestAppContext) {
    let (view, cx) = text_look(cx, "keep me");
    cx.simulate_keystrokes("ctrl-e x");
    assert!(view.update(cx, |v, _| v.text_has_unsaved()));
    // Esc leaves the caret, then clears the selection; the card stays either way.
    cx.simulate_keystrokes("escape");
    assert!(!view.update(cx, |v, _| v.look_text_edit));
    assert!(view.update(cx, |v, _| v.quick_look));
    // Closing now asks, and keeps the card until the question is answered.
    cx.simulate_keystrokes("escape");
    cx.simulate_keystrokes("escape");
    assert!(view.update(cx, |v, _| v.confirm_title().is_some()));
    assert!(view.update(cx, |v, _| v.quick_look));
    // Confirming throws the edit away and closes.
    cx.simulate_keystrokes("enter");
    assert!(!view.update(cx, |v, _| v.quick_look));
    assert_eq!(saved(&view, cx), b"keep me".to_vec());
}

#[gpui::test]
fn ime_composition_replaces_the_selection_and_commits(cx: &mut TestAppContext) {
    let (view, cx) = text_look(cx, "hi\nthere");
    cx.simulate_keystrokes("ctrl-e");
    cx.simulate_keystrokes("ctrl-a");
    assert!(view.update(cx, |v, _| v.text_has_selection()));
    // The platform asks for the text and the selection before it starts a composition.
    view.update_in(cx, |v, window, cx| {
        assert_eq!(v.text_length_utf16(window, cx), Some(8));
        let mut actual = None;
        assert_eq!(
            v.text_for_range(0..8, &mut actual, window, cx).as_deref(),
            Some("hi\nthere")
        );
        assert_eq!(actual, Some(0..8));
        let sel = v
            .selected_text_range(false, window, cx)
            .expect("a selection");
        assert_eq!(sel.range, 0..8);
        // Typing pinyin replaces the whole selection with a marked composition.
        v.replace_and_mark_text_in_range(Some(0..8), "zhong", None, window, cx);
        assert_eq!(v.marked_text_range(window, cx), Some(0..5));
        // The next composition step replaces the marked run only.
        v.replace_and_mark_text_in_range(Some(0..5), "\u{4e2d}", None, window, cx);
        assert_eq!(v.marked_text_range(window, cx), Some(0..1));
        // Committing replaces it for good, leaving a caret after the text.
        v.replace_text_in_range(Some(0..1), "\u{4e2d}\u{6587}", window, cx);
        assert_eq!(v.marked_text_range(window, cx), None);
        assert!(!v.text_has_selection());
    });
    cx.run_until_parked();
    assert_eq!(
        view.read_with(cx, |v, _| buffer(v)).as_deref(),
        Some("中文")
    );
    assert!(view.update(cx, |v, _| v.text_has_unsaved()));
    cx.simulate_keystrokes("ctrl-s");
    assert_eq!(saved(&view, cx), "中文".as_bytes().to_vec());
}

#[gpui::test]
fn the_find_bar_takes_the_input_while_it_is_open(cx: &mut TestAppContext) {
    let (view, cx) = text_look(cx, "one two");
    cx.simulate_keystrokes("ctrl-e");
    assert!(view.update(cx, |v, _| v.text_can_type()));
    cx.simulate_keystrokes("ctrl-f");
    assert!(view.update(cx, |v, _| v.text_find.is_some()));
    assert!(
        !view.update(cx, |v, _| v.text_can_type()),
        "the field owns the input, or an IME would write into the document"
    );
    cx.simulate_keystrokes("escape");
    assert!(view.update(cx, |v, _| v.text_can_type()));
}

#[gpui::test]
fn markdown_ctrl_e_edits_and_ctrl_s_writes_bytes(cx: &mut TestAppContext) {
    // UTF-8 BOM, CRLF, and Markdown syntax that a re-serializer would rewrite.
    let bytes = b"\xEF\xBB\xBF# Title\r\n\r\nKeep *this* line.\r\n";
    let (view, cx) = markdown_look(cx, bytes);
    cx.simulate_keystrokes("ctrl-e");
    assert!(view.update(cx, |v, _| v.look_text_edit));
    // The caret starts at the top: typing lands before the heading marker.
    cx.simulate_keystrokes("x");
    assert!(view.update(cx, |v, _| v.text_has_unsaved()));
    cx.simulate_keystrokes("ctrl-s");
    wait_until(cx, &view, "the save", |v| !v.look_text_saving);
    assert_eq!(
        saved_named(&view, cx, "a.md"),
        b"\xEF\xBB\xBFx# Title\r\n\r\nKeep *this* line.\r\n".to_vec(),
        "the BOM and CRLF stay, and untouched Markdown keeps its bytes"
    );
}

#[gpui::test]
fn leaving_markdown_edit_rerenders_from_buffer(cx: &mut TestAppContext) {
    let body = b"# Title\n\nbody\n";
    let (view, cx) = markdown_look(cx, body);
    cx.simulate_keystrokes("ctrl-e ctrl-a x");
    assert_eq!(
        view.update(cx, |v, _| buffer(v)).as_deref(),
        Some("x"),
        "the source shows what was typed"
    );
    cx.simulate_keystrokes("escape");
    assert!(!view.update(cx, |v, _| v.look_text_edit));
    let paragraph = view.update(cx, |v, _| {
        let Some(PreviewBody::Markdown { doc, .. }) =
            v.preview.as_ref().map(|preview| &preview.body)
        else {
            panic!("a Markdown page");
        };
        match doc.blocks.first() {
            Some(arke_core::markdown::Block::Paragraph(text)) => Some(text.text.clone()),
            _ => None,
        }
    });
    assert_eq!(
        paragraph.as_deref(),
        Some("x"),
        "the page follows the unsaved buffer"
    );
    assert_eq!(
        saved_named(&view, cx, "a.md"),
        body.to_vec(),
        "leaving the editor does not write the file"
    );
}

#[gpui::test]
fn markdown_reading_does_not_open_text_find(cx: &mut TestAppContext) {
    let (view, cx) = markdown_look(cx, b"# Title\n");
    cx.simulate_keystrokes("ctrl-f");
    assert!(view.update(cx, |v, _| v.text_find.is_none()));
    assert!(
        view.update(cx, |v, _| v.quick_look),
        "Ctrl+F stays in the card instead of filtering the folder"
    );
    cx.simulate_keystrokes("ctrl-e");
    cx.simulate_keystrokes("ctrl-f");
    assert!(view.update(cx, |v, _| v.text_find.is_some()));
}

#[gpui::test]
fn ctrl_e_edits_in_the_rendered_page(cx: &mut TestAppContext) {
    let (view, cx) = markdown_look(cx, b"# Title\n\n- one\n");
    cx.simulate_keystrokes("ctrl-e");
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("look-rich").is_some(),
        "the page itself becomes the editor"
    );
    assert!(
        cx.debug_bounds("look-markdown-live").is_none(),
        "no second pane and no split scroll"
    );
    // The caret's line shows its source; the list below is already projected.
    let (first, bullet) = view.update(cx, |v, _| {
        let layout = v.look_rich.borrow();
        let layout = layout.as_ref().expect("the page is laid out");
        (
            layout.lines[0].text.to_string(),
            layout.lines[2].text.to_string(),
        )
    });
    assert_eq!(first, "# Title", "the caret line shows its source");
    assert_eq!(bullet, "one", "the other lines hide the marker");
    // Typing at the top makes the heading a paragraph.
    cx.simulate_keystrokes("x");
    cx.run_until_parked();
    let body = view.update(cx, |v, _| {
        let preview = v.preview.as_ref()?;
        let PreviewBody::Markdown { text, .. } = &preview.body else {
            return None;
        };
        text.line_text(0)
    });
    assert_eq!(
        body,
        Some("x# Title".to_owned()),
        "the buffer follows the rendered page"
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("look-rich").is_none(),
        "leaving drops the editor"
    );
    assert!(view.update(cx, |v, _| v.look_rich.borrow().is_none()));
}

#[gpui::test]
fn clicking_a_task_box_toggles_it(cx: &mut TestAppContext) {
    let (view, cx) = markdown_look(cx, b"text\n- [ ] one\n");
    cx.simulate_keystrokes("ctrl-e");
    cx.run_until_parked();
    let at = view
        .update(cx, |v, _| {
            let layout = v.look_rich.borrow();
            let layout = layout.as_ref()?;
            let laid = layout.lines.get(1)?;
            let bounds = (*v.look_rich_bounds.borrow())?;
            Some(gpui::point(
                bounds.left() + laid.prefix_x + px(2.),
                bounds.top() + laid.top + laid.line_height / 2.,
            ))
        })
        .expect("the task line is laid out");
    cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    let line = view.update(cx, |v, _| {
        let PreviewBody::Markdown { text, .. } = &v.preview.as_ref()?.body else {
            return None;
        };
        text.line_text(1)
    });
    assert_eq!(line.as_deref(), Some("- [x] one"));
}

#[gpui::test]
fn clicking_inline_text_maps_to_the_source(cx: &mut TestAppContext) {
    let (view, cx) = markdown_look(cx, b"# Title\n\n**bold** tail\n");
    cx.simulate_keystrokes("ctrl-e");
    cx.run_until_parked();
    let at = view
        .update(cx, |v, _| {
            let layout = v.look_rich.borrow();
            let layout = layout.as_ref()?;
            let laid = layout.lines.get(2)?;
            let wrapped = laid.wrapped.as_ref()?;
            let p = wrapped.position_for_index(2, laid.line_height)?;
            let bounds = (*v.look_rich_bounds.borrow())?;
            Some(gpui::point(
                bounds.left() + laid.x + p.x,
                bounds.top() + laid.top + laid.line_height / 2.,
            ))
        })
        .expect("the inline line is laid out");
    cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    let caret = view.update(cx, |v, _| {
        v.look_text_sel.map(|sel| (sel.head.line, sel.head.col))
    });
    assert_eq!(
        caret,
        Some((2, 4)),
        "display index 2 of `bold` is source byte 4"
    );
}

#[gpui::test]
fn ctrl_f_finds_inside_the_rich_page(cx: &mut TestAppContext) {
    let (view, cx) = markdown_look(cx, b"# Title\n\nbeta here\nbeta again\n");
    cx.simulate_keystrokes("ctrl-e ctrl-f");
    assert!(view.update(cx, |v, _| v.text_find.is_some()));
    cx.simulate_keystrokes("b e t a");
    wait_until(cx, &view, "the hits", |v| {
        v.text_find
            .as_ref()
            .is_some_and(|find| find.hits.len() == 2)
    });
    assert_eq!(
        view.update(cx, |v, _| v.look_text_sel.map(|sel| sel.head.line)),
        Some(2)
    );
    cx.simulate_keystrokes("enter");
    assert_eq!(
        view.update(cx, |v, _| v.look_text_sel.map(|sel| sel.head.line)),
        Some(3)
    );
    cx.simulate_keystrokes("escape");
    assert!(view.update(cx, |v, _| v.text_find.is_none()));
    assert!(view.update(cx, |v, _| v.look_text_edit));
}

#[gpui::test]
fn a_huge_markdown_page_falls_back_to_the_source_editor(cx: &mut TestAppContext) {
    let body = "# Title\n".repeat(401);
    let (view, cx) = markdown_look(cx, body.as_bytes());
    cx.simulate_keystrokes("ctrl-e");
    cx.run_until_parked();
    assert!(
        view.update(cx, |v, _| v.notice.is_some()),
        "the fallback is explained"
    );
    assert!(view.update(cx, |v, _| v.look_text_edit));
    assert!(cx.debug_bounds("look-rich").is_none());
}

#[gpui::test]
fn rich_markdown_accepts_ime_composition(cx: &mut TestAppContext) {
    let (view, cx) = markdown_look(cx, b"# A\n");
    cx.simulate_keystrokes("ctrl-e ctrl-a");
    view.update_in(cx, |v, window, cx| {
        v.replace_and_mark_text_in_range(Some(0..4), "zhong", None, window, cx);
        assert_eq!(v.marked_text_range(window, cx), Some(0..5));
        v.replace_text_in_range(Some(0..5), "\u{4e2d}\u{6587}", window, cx);
        assert_eq!(v.marked_text_range(window, cx), None);
    });
    cx.run_until_parked();
    assert_eq!(
        view.update(cx, |v, _| buffer(v)).as_deref(),
        Some("\u{4e2d}\u{6587}")
    );
}

#[gpui::test]
fn table_cells_are_shown_and_editable(cx: &mut TestAppContext) {
    let (view, cx) = markdown_look(cx, b"text\n\n| Name | Age |\n|---|---|\n| **Ann** | 3 |\n");
    cx.simulate_keystrokes("ctrl-e");
    cx.run_until_parked();
    let (header, cells, rule) = view
        .update(cx, |v, _| {
            let layout = v.look_rich.borrow();
            let layout = layout.as_ref()?;
            let header = layout.lines.get(2)?;
            let body = layout.lines.get(4)?;
            Some((
                header.header,
                body.cells
                    .as_ref()?
                    .iter()
                    .map(|cell| cell.text.to_string())
                    .collect::<Vec<_>>(),
                layout.lines.get(3)?.rule,
            ))
        })
        .expect("the table is laid out");
    assert!(header, "the first row is the header");
    assert_eq!(cells, ["Ann", "3"], "inline markers are hidden in cells");
    assert!(rule, "the delimiter row is a rule");

    let at = view
        .update(cx, |v, _| {
            let layout = v.look_rich.borrow();
            let layout = layout.as_ref()?;
            let laid = layout.lines.get(4)?;
            let cell = laid.cells.as_ref()?.first()?;
            let p = cell
                .wrapped
                .as_ref()?
                .position_for_index(0, laid.line_height)?;
            let bounds = (*v.look_rich_bounds.borrow())?;
            Some(gpui::point(
                bounds.left() + cell.x + px(6.) + p.x,
                bounds.top() + laid.top + px(2.),
            ))
        })
        .expect("the body cell is laid out");
    cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    let caret = view.update(cx, |v, _| {
        v.look_text_sel.map(|sel| (sel.head.line, sel.head.col))
    });
    assert_eq!(caret, Some((4, 4)), "the click lands inside `Ann`");
    cx.simulate_keystrokes("x");
    let line = view.update(cx, |v, _| {
        let PreviewBody::Markdown { text, .. } = &v.preview.as_ref()?.body else {
            return None;
        };
        text.line_text(4)
    });
    assert_eq!(line.as_deref(), Some("| **xAnn** | 3 |"));
}

#[gpui::test]
fn closing_with_unsaved_markdown_asks_first(cx: &mut TestAppContext) {
    let body = b"keep me\n";
    let (view, cx) = markdown_look(cx, body);
    cx.simulate_keystrokes("ctrl-e x");
    assert!(view.update(cx, |v, _| v.text_has_unsaved()));
    // Esc leaves the caret, then clears the selection; the card stays either way.
    cx.simulate_keystrokes("escape");
    assert!(!view.update(cx, |v, _| v.look_text_edit));
    assert!(view.update(cx, |v, _| v.quick_look));
    // Closing now asks, and keeps the card until the question is answered.
    cx.simulate_keystrokes("escape");
    cx.simulate_keystrokes("escape");
    assert!(view.update(cx, |v, _| v.confirm_title().is_some()));
    assert!(view.update(cx, |v, _| v.quick_look));
    // Confirming throws the edit away and closes.
    cx.simulate_keystrokes("enter");
    assert!(!view.update(cx, |v, _| v.quick_look));
    assert_eq!(saved_named(&view, cx, "a.md"), body.to_vec());
}
