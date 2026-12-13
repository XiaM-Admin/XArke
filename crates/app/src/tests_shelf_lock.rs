//! GPUI tests for the shelf's password (`crate::shelf_lock`): a stored password sealing every
//! start, the sealed sidebar and its notice, unlocking with a wrong and then the right password, a
//! check that lands after Escape, locking again, changing and removing the password, and the reset
//! for a forgotten one.

use super::*;
use crate::settings::{SettingsStore, ShelfIdleLock, ShelfUnlockGesture};
use crate::shelf::{LockConfig, ShelfStore, make_lock_config, verify_lock};
use crate::shelf_lock::ShelfLockDialog;
use gpui::{Modifiers, MouseButton};

/// A `shelf.json` holding `items` and, when given, a password.
fn shelf_file(items: &[(&str, bool)], password: Option<&str>) -> Vec<u8> {
    let items: Vec<serde_json::Value> = items
        .iter()
        .map(|(path, is_dir)| serde_json::json!({ "path": path, "is_dir": is_dir }))
        .collect();
    let mut file = serde_json::json!({ "version": 2, "items": items });
    if let Some(password) = password {
        file["lock"] = serde_json::to_value(make_lock_config(password)).unwrap();
    }
    serde_json::to_vec(&file).unwrap()
}

/// Starts the session from a file's bytes, as the app does once its background read lands.
fn start(cx: &mut VisualTestContext, items: &[(&str, bool)], password: Option<&str>) {
    let bytes = shelf_file(items, password);
    cx.update(|_, cx| {
        ShelfStore::global(cx).update(cx, |store, cx| store.load_for_test(&bytes, cx));
    });
    cx.run_until_parked();
}

fn items_on_shelf(cx: &mut VisualTestContext) -> usize {
    cx.update(|_, cx| ShelfStore::global(cx).read(cx).shelf().len())
}

fn locked(cx: &mut VisualTestContext) -> bool {
    cx.update(|_, cx| ShelfStore::global(cx).read(cx).locked())
}

fn lock_config(cx: &mut VisualTestContext) -> Option<LockConfig> {
    cx.update(|_, cx| ShelfStore::global(cx).read(cx).lock_config().cloned())
}

fn refresh(cx: &mut VisualTestContext) {
    for _ in 0..3 {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }
}

fn dialog(ws: &Entity<Workspace>, cx: &mut VisualTestContext) -> Option<Entity<ShelfLockDialog>> {
    ws.update(cx, |ws, _| ws.shelf_lock_for_test())
}

/// Waits for the shelf's state to satisfy `pred`, keeping the UI going: hashing runs on a thread
/// of its own.
fn wait_state(
    cx: &mut VisualTestContext,
    what: &str,
    mut pred: impl FnMut(&mut VisualTestContext) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        cx.run_until_parked();
        if pred(cx) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Waits for the dialog to be open or closed (`open`).
fn wait_dialog(
    ws: &Entity<Workspace>,
    cx: &mut VisualTestContext,
    open: bool,
) -> Option<Entity<ShelfLockDialog>> {
    wait_state(cx, &format!("the dialog open: {open}"), |cx| {
        dialog(ws, cx).is_some() == open
    });
    dialog(ws, cx)
}

/// Types a password into both entries and presses Enter.
fn enter(dialog: &Entity<ShelfLockDialog>, cx: &mut VisualTestContext, password: &str) {
    dialog.update(cx, |dialog, cx| {
        dialog.type_for_test(password, cx);
        dialog.submit_for_test(cx);
    });
}

fn menu(ws: &Entity<Workspace>, cx: &mut VisualTestContext) -> Vec<String> {
    ws.update(cx, |ws, cx| ws.shelf_menu_labels_for_test(cx))
}

/// Takes the shelf's menu row with this label, as a right click on its row would.
fn pick(ws: &Entity<Workspace>, cx: &mut VisualTestContext, label: String) {
    let labels = menu(ws, cx);
    let ix = labels
        .iter()
        .position(|row| *row == label)
        .unwrap_or_else(|| panic!("{label} in the shelf's menu: {labels:?}"));
    ws.update_in(cx, |ws, window, cx| {
        ws.pick_shelf_row_for_test(ix, window, cx);
    });
    cx.run_until_parked();
}

fn open_shelf(ws: &Entity<Workspace>, cx: &mut VisualTestContext) {
    ws.update(cx, Workspace::toggle_shelf_for_test);
    refresh(cx);
}

/// Sets the clicks that open the locked shelf, as the Settings dropdown does.
fn set_gesture(cx: &mut VisualTestContext, gesture: ShelfUnlockGesture) {
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.shelf_unlock_gesture = gesture, cx);
        });
    });
    cx.run_until_parked();
}

/// One press and release at `at`; `click_count` is the count a repeated click reports (2 for the
/// second click of a double click).
fn click_here(cx: &mut VisualTestContext, at: gpui::Point<gpui::Pixels>, click_count: usize) {
    cx.simulate_event(gpui::MouseDownEvent {
        button: MouseButton::Left,
        position: at,
        modifiers: gpui::Modifiers::none(),
        click_count,
        first_mouse: false,
    });
    cx.simulate_event(gpui::MouseUpEvent {
        button: MouseButton::Left,
        position: at,
        modifiers: gpui::Modifiers::none(),
        click_count,
    });
    cx.run_until_parked();
}

/// Clicks the Shelf row in the sidebar with this click count.
fn click_shelf_row(cx: &mut VisualTestContext, click_count: usize) {
    let at = cx
        .debug_bounds("shelf-row")
        .expect("the shelf's row is drawn")
        .center();
    click_here(cx, at, click_count);
}

/// A press on the veil, outside the dialog's panel.
fn outside_the_dialog() -> gpui::Point<gpui::Pixels> {
    gpui::point(gpui::px(3.), gpui::px(3.))
}

/// The names `dir` holds, read off the UI thread (`FakeFs` refuses to work on it).
fn on_the_disk(fs: &Arc<FakeFs>, dir: &Path) -> Vec<String> {
    let fs = Arc::clone(fs);
    let dir = dir.to_path_buf();
    std::thread::spawn(move || fake_names(&fs, &dir))
        .join()
        .unwrap_or_default()
}

/// Two files on the shelf behind a password, in a workspace showing their folder.
#[allow(
    clippy::type_complexity,
    reason = "the fixture's four parts, read at the call site"
)]
fn sealed(
    cx: &mut TestAppContext,
) -> (
    Entity<Workspace>,
    Entity<Explorer>,
    Arc<FakeFs>,
    Arc<FakeShell>,
    &mut VisualTestContext,
) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\s", vec![file("a.txt", 1), file("b.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\s");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\s"));
    start(
        cx,
        &[(r"C:\s\a.txt", false), (r"C:\s\b.txt", false)],
        Some("hunter2"),
    );
    (ws, view, fs, shell, cx)
}

/// A shelf file with a password starts sealed: no item name, count or action is drawn anywhere,
/// the menu offers the way in only, and every way of adding is refused with a notice.
#[gpui::test]
fn a_stored_password_starts_the_shelf_sealed(cx: &mut TestAppContext) {
    let (ws, view, _fs, shell, cx) = sealed(cx);
    // The items are held, but nobody sees them.
    assert_eq!(items_on_shelf(cx), 2);
    assert!(locked(cx));
    assert!(lock_config(cx).is_some());

    open_shelf(&ws, cx);
    assert!(cx.debug_bounds("shelf-locked").is_some(), "the padlock");
    assert!(cx.debug_bounds("shelf-item-0").is_none(), "no item row");
    assert!(cx.debug_bounds("shelf-item-1").is_none());
    assert!(cx.debug_bounds("shelf-copy-here").is_none());
    assert!(cx.debug_bounds("shelf-unlock").is_some());
    assert!(cx.debug_bounds("shelf-forgot-password").is_some());
    assert_eq!(menu(&ws, cx), [t!("shelf.unlock").into_owned()]);

    // Ctrl+Shift+A is refused with the notice; a drop that got through changes nothing either.
    cx.simulate_keystrokes("ctrl-a ctrl-shift-a");
    assert_eq!(
        view.update(cx, |v, _| v.notice.clone()),
        Some(t!("shelf.locked_notice").into_owned())
    );
    assert_eq!(items_on_shelf(cx), 2);
    view.update(cx, |v, _| v.notice = None);
    view.update(cx, |v, cx| {
        v.add_dropped_to_shelf(vec![(PathBuf::from(r"C:\s\a.txt"), false)], cx);
    });
    assert_eq!(
        view.update(cx, |v, _| v.notice.clone()),
        Some(t!("shelf.locked_notice").into_owned())
    );
    assert_eq!(items_on_shelf(cx), 2);

    // "Copy here" copies nothing.
    view.update(cx, |v, _| v.notice = None);
    view.update(cx, |v, cx| v.shelf_to_here(false, cx));
    assert_eq!(
        view.update(cx, |v, _| v.notice.clone()),
        Some(t!("shelf.locked_notice").into_owned())
    );
    assert!(shell.ops().is_empty());
}

/// A password set before the file's background read lands wins over the file's lock but not over
/// its items: the shelf comes up sealed with the items the file held.
#[gpui::test]
fn a_password_set_before_the_file_arrives_keeps_its_items(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\s", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\s");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\s"));
    cx.update(|_, cx| {
        ShelfStore::global(cx).update(cx, |store, cx| {
            store.set_lock(make_lock_config("hunter2"), true, cx);
        });
    });
    assert!(locked(cx));
    start(cx, &[(r"C:\s\a.txt", false)], None);
    assert_eq!(items_on_shelf(cx), 1, "the file's items still load");
    assert!(
        locked(cx),
        "the password set before the read still seals it"
    );
    let config = lock_config(cx).expect("the password set before the read is kept");
    assert!(verify_lock(&config, "hunter2"));
}

/// A wrong password keeps the dialog, saying so; the right one shows the items at once.
#[gpui::test]
fn a_wrong_password_stays_asking_and_the_right_one_opens_the_shelf(cx: &mut TestAppContext) {
    let (ws, _view, _fs, _shell, cx) = sealed(cx);
    open_shelf(&ws, cx);
    pick(&ws, cx, t!("shelf.unlock").into_owned());
    let open = wait_dialog(&ws, cx, true).expect("the dialog opens");

    enter(&open, cx, "guess");
    wait_state(cx, "the wrong password said", |cx| {
        dialog(&ws, cx).is_some_and(|d| d.read_with(cx, |d, _| d.wrong_for_test()))
    });
    assert!(locked(cx), "a wrong password unlocks nothing");
    assert!(dialog(&ws, cx).is_some(), "the dialog stays");

    enter(&open, cx, "hunter2");
    wait_dialog(&ws, cx, false);
    assert!(!locked(cx));
    refresh(cx);
    assert!(cx.debug_bounds("shelf-item-0").is_some());
    assert!(cx.debug_bounds("shelf-item-1").is_some());
    assert!(cx.debug_bounds("shelf-locked").is_none());
    let labels = menu(&ws, cx);
    assert!(
        labels.contains(&t!("shelf.copy_here").into_owned()),
        "{labels:?}"
    );
    assert!(
        labels.contains(&t!("shelf.lock").into_owned()),
        "{labels:?}"
    );
}

/// Unlocking opens the group where the password was typed: the folded heading's dialog, once the
/// right password is in, leaves the items on screen instead of asking for another click.
#[gpui::test]
fn unlocking_expands_the_folded_shelf(cx: &mut TestAppContext) {
    let (ws, _view, _fs, _shell, cx) = sealed(cx);
    refresh(cx);
    set_gesture(cx, ShelfUnlockGesture::Double);
    assert!(
        cx.debug_bounds("shelf-locked").is_none(),
        "sealed and folded to its heading"
    );

    click_shelf_row(cx, 2);
    assert!(dialog(&ws, cx).is_some(), "the second click asks");
    let open = wait_dialog(&ws, cx, true).expect("the dialog opens");
    enter(&open, cx, "hunter2");
    wait_dialog(&ws, cx, false);
    assert!(!locked(cx));
    refresh(cx);
    assert!(
        cx.debug_bounds("shelf-item-0").is_some(),
        "the items are out without another click"
    );
    assert!(cx.debug_bounds("shelf-item-1").is_some());
    assert!(cx.debug_bounds("shelf-locked").is_none());
}

/// A check that lands after Escape belongs to no dialog: the shelf stays sealed.
#[gpui::test]
fn a_password_check_that_lands_after_escape_unlocks_nothing(cx: &mut TestAppContext) {
    let (ws, _view, _fs, _shell, cx) = sealed(cx);
    pick(&ws, cx, t!("shelf.unlock").into_owned());
    let open = wait_dialog(&ws, cx, true).expect("the dialog opens");

    // Submitted and cancelled in one turn, before the thread's answer can be looked at.
    open.update(cx, |dialog, cx| {
        dialog.type_for_test("hunter2", cx);
        dialog.submit_for_test(cx);
    });
    cx.dispatch_action(crate::shelf_lock::ShelfLockCancel);
    wait_dialog(&ws, cx, false);
    // Give the answer time to land: it must be dropped.
    for _ in 0..40 {
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(locked(cx), "the late answer must not open the shelf");
    assert!(dialog(&ws, cx).is_none());
    assert_eq!(menu(&ws, cx), [t!("shelf.unlock").into_owned()]);
}

/// Setting a password seals the shelf at once; the file a restart reads takes only the new one
/// after a change; "Lock now" seals it again; removing the password keeps the items.
#[gpui::test]
fn setting_changing_and_removing_the_password(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\s", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\s");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\s"));
    start(cx, &[(r"C:\s\a.txt", false)], None);
    assert!(!locked(cx));
    assert!(lock_config(cx).is_none(), "an old file has no password");

    // Two different entries lock nothing and say so.
    pick(&ws, cx, t!("shelf.lock_setup").into_owned());
    let open = wait_dialog(&ws, cx, true).expect("the dialog opens");
    open.update(cx, |dialog, cx| {
        dialog.type_for_test("hunter2", cx);
        dialog.type_confirm_for_test("hunter3", cx);
        dialog.submit_for_test(cx);
    });
    assert!(open.update(cx, |dialog, _| dialog.mismatch_for_test()));
    assert!(!locked(cx));
    assert!(lock_config(cx).is_none());

    // Matching ones lock it at once, and the hash is the one saved.
    enter(&open, cx, "hunter2");
    wait_dialog(&ws, cx, false);
    assert!(locked(cx));
    let config = lock_config(cx).expect("the password is saved");
    assert!(verify_lock(&config, "hunter2"));
    assert!(!verify_lock(&config, "hunter3"));

    // "Lock now" after unlocking seals it again without a restart.
    pick(&ws, cx, t!("shelf.unlock").into_owned());
    let open = wait_dialog(&ws, cx, true).expect("the dialog opens");
    enter(&open, cx, "hunter2");
    wait_dialog(&ws, cx, false);
    assert!(!locked(cx));
    pick(&ws, cx, t!("shelf.lock").into_owned());
    assert!(locked(cx));

    // Change: the shelf stays open here, and the file a restart reads takes only the new one.
    pick(&ws, cx, t!("shelf.unlock").into_owned());
    let open = wait_dialog(&ws, cx, true).expect("the dialog opens");
    enter(&open, cx, "hunter2");
    wait_dialog(&ws, cx, false);
    pick(&ws, cx, t!("shelf.change_password").into_owned());
    let open = wait_dialog(&ws, cx, true).expect("the dialog opens");
    enter(&open, cx, "next-one");
    wait_dialog(&ws, cx, false);
    assert!(!locked(cx), "changing keeps the shelf open here");
    assert!(verify_lock(&lock_config(cx).unwrap(), "next-one"));
    let bytes = cx.update(|_, cx| ShelfStore::global(cx).read(cx).bytes_for_test());
    let tmp_dir = tempfile::tempdir().unwrap();
    let file = tmp_dir.path().join("shelf.json");
    std::fs::write(&file, bytes).unwrap();
    let saved = crate::shelf::load(&file).unwrap();
    let saved = saved.lock.expect("the file holds the password");
    assert!(verify_lock(&saved, "next-one"));
    assert!(!verify_lock(&saved, "hunter2"), "the old one stops working");

    // Removed: the items stay, the shelf stays open, and the next start has no password.
    pick(&ws, cx, t!("shelf.remove_password").into_owned());
    let open = wait_dialog(&ws, cx, true).expect("the dialog opens");
    open.update(cx, ShelfLockDialog::submit_for_test);
    wait_dialog(&ws, cx, false);
    assert!(lock_config(cx).is_none());
    assert!(!locked(cx));
    assert_eq!(items_on_shelf(cx), 1);
    assert!(menu(&ws, cx).contains(&t!("shelf.lock_setup").into_owned()));
}

/// "Forgot password?" warns, then clears the items and the password, leaving an empty unlocked
/// shelf; the files the items pointed to are untouched.
#[gpui::test]
fn forgetting_the_password_clears_the_shelf_and_keeps_the_files(cx: &mut TestAppContext) {
    let (ws, _view, fs, _shell, cx) = sealed(cx);
    open_shelf(&ws, cx);
    let at = cx
        .debug_bounds("shelf-forgot-password")
        .expect("the link is drawn")
        .center();
    cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    let open = wait_dialog(&ws, cx, true).expect("the reset asks first");
    // Nothing has happened yet: it waits for the confirmation.
    assert_eq!(items_on_shelf(cx), 2);
    assert!(locked(cx));

    open.update(cx, ShelfLockDialog::submit_for_test);
    wait_dialog(&ws, cx, false);
    assert!(lock_config(cx).is_none());
    assert!(!locked(cx));
    assert_eq!(items_on_shelf(cx), 0);
    assert_eq!(on_the_disk(&fs, Path::new(r"C:\s")), ["a.txt", "b.txt"]);
    refresh(cx);
    assert!(cx.debug_bounds("shelf-locked").is_none());
}

/// The setting off, as it ships: one click on the locked row opens and closes the placeholder, as
/// it always has, and no password dialog comes up.
#[gpui::test]
fn with_the_gesture_off_one_click_still_toggles_the_locked_row(cx: &mut TestAppContext) {
    let (ws, view, _fs, _shell, cx) = sealed(cx);
    refresh(cx);
    assert_eq!(settings(cx).shelf_unlock_gesture, ShelfUnlockGesture::Off);

    click_shelf_row(cx, 1);
    refresh(cx);
    assert!(cx.debug_bounds("shelf-locked").is_some(), "the row opened");
    assert!(dialog(&ws, cx).is_none(), "no password dialog");

    click_shelf_row(cx, 2);
    refresh(cx);
    assert!(cx.debug_bounds("shelf-locked").is_none(), "the row closed");
    assert_eq!(
        view.update(cx, |v, _| v.notice.clone()),
        None,
        "nothing said"
    );
    assert!(locked(cx));
}

/// With Double: one click on the locked row does nothing at all (no open, no dialog, nothing
/// said), and the second click of a double click opens the password dialog where the row stands
/// instead of expanding it. Esc closes it.
#[gpui::test]
fn a_double_click_gesture_opens_the_dialog_on_the_second_click(cx: &mut TestAppContext) {
    let (ws, view, _fs, _shell, cx) = sealed(cx);
    refresh(cx);
    set_gesture(cx, ShelfUnlockGesture::Double);

    click_shelf_row(cx, 1);
    refresh(cx);
    assert!(
        cx.debug_bounds("shelf-locked").is_none(),
        "one click expands nothing"
    );
    assert!(dialog(&ws, cx).is_none(), "and asks for nothing");
    assert_eq!(
        view.update(cx, |v, _| v.notice.clone()),
        None,
        "and says nothing"
    );
    assert!(locked(cx));

    click_shelf_row(cx, 2);
    refresh(cx);
    assert!(dialog(&ws, cx).is_some(), "the second click asks");
    assert!(
        cx.debug_bounds("shelf-locked").is_none(),
        "the dialog opens instead of the placeholder"
    );

    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(dialog(&ws, cx).is_none(), "Esc closes it");
    assert!(locked(cx), "and the shelf stays sealed");
    refresh(cx);
    assert!(
        cx.debug_bounds("shelf-locked").is_none(),
        "still not expanded"
    );
}

/// With Triple: the first and second clicks do nothing, and the third opens the dialog.
#[gpui::test]
fn a_triple_click_gesture_opens_the_dialog_on_the_third_click(cx: &mut TestAppContext) {
    let (ws, _view, _fs, _shell, cx) = sealed(cx);
    refresh(cx);
    set_gesture(cx, ShelfUnlockGesture::Triple);

    for clicks in [1, 2] {
        click_shelf_row(cx, clicks);
        refresh(cx);
        assert!(
            cx.debug_bounds("shelf-locked").is_none(),
            "{clicks} click(s) expand nothing"
        );
        assert!(dialog(&ws, cx).is_none(), "{clicks} click(s) ask nothing");
    }

    click_shelf_row(cx, 3);
    refresh(cx);
    assert!(dialog(&ws, cx).is_some(), "the third click asks");
    assert!(
        cx.debug_bounds("shelf-locked").is_none(),
        "and opens nothing"
    );
}

/// The clicks that opened the dialog keep coming (a triple click after a double-click setting, or
/// a mouse set to a longer sequence): their tail lands on the veil and must not close the dialog
/// it just opened. A single click outside afterwards still cancels.
#[gpui::test]
fn the_tail_of_the_opening_click_does_not_close_the_dialog(cx: &mut TestAppContext) {
    let (ws, _view, _fs, _shell, cx) = sealed(cx);
    refresh(cx);
    set_gesture(cx, ShelfUnlockGesture::Double);
    click_shelf_row(cx, 1);
    click_shelf_row(cx, 2);
    assert!(dialog(&ws, cx).is_some(), "the dialog opened");

    click_here(cx, outside_the_dialog(), 3);
    assert!(dialog(&ws, cx).is_some(), "the tail leaves it open");
    assert!(locked(cx));

    click_here(cx, outside_the_dialog(), 1);
    assert!(dialog(&ws, cx).is_none(), "a single click outside cancels");
    assert!(locked(cx), "and unlocks nothing");
}

/// The gesture only guards clicks on the row: the row's menu, the placeholder's own Unlock button
/// and the keyboard's toggle work on one click as they always have.
#[gpui::test]
fn the_explicit_unlock_ways_ignore_the_gesture(cx: &mut TestAppContext) {
    let (ws, _view, _fs, _shell, cx) = sealed(cx);
    refresh(cx);
    set_gesture(cx, ShelfUnlockGesture::Triple);

    // The menu's "Unlock…".
    pick(&ws, cx, t!("shelf.unlock").into_owned());
    assert!(dialog(&ws, cx).is_some(), "the menu asks with one click");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(dialog(&ws, cx).is_none());

    // The keyboard's toggle opens the placeholder, and its Unlock button asks on one click.
    open_shelf(&ws, cx);
    assert!(cx.debug_bounds("shelf-locked").is_some(), "the placeholder");
    let at = cx
        .debug_bounds("shelf-unlock")
        .expect("the button is drawn")
        .center();
    cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    assert!(dialog(&ws, cx).is_some(), "the button asks with one click");
}

/// The gesture guards the locked shelf only: an unlocked one still opens and closes on one click.
#[gpui::test]
fn an_unlocked_shelf_still_toggles_on_one_click(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\s", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\s");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\s"));
    start(cx, &[(r"C:\s\a.txt", false)], None);
    refresh(cx);
    set_gesture(cx, ShelfUnlockGesture::Double);

    click_shelf_row(cx, 1);
    refresh(cx);
    assert!(cx.debug_bounds("shelf-item-0").is_some(), "the row opened");
    assert!(dialog(&ws, cx).is_none(), "no password dialog");
}

/// The Settings page's Shelf row lists the three choices and picking one sets the setting.
#[gpui::test]
fn the_settings_page_offers_the_three_unlock_gestures(cx: &mut TestAppContext) {
    use crate::popup::{Monitor, ScreenRect};
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\s", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\s");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\s"));
    start(cx, &[(r"C:\s\a.txt", false)], Some("hunter2"));
    let scale = cx.update(|window, _| window.scale_factor());
    crate::popup::set_test_monitors(vec![Monitor {
        bounds: ScreenRect::new(0, 0, 8000, 6000),
        work: ScreenRect::new(0, 0, 8000, 6000),
        scale,
    }]);
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(3000.)));
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        ws.settings_category_for_test(&t!("settings.files"), cx);
    });
    cx.run_until_parked();
    assert_eq!(
        settings(cx).shelf_unlock_gesture,
        ShelfUnlockGesture::Off,
        "off by default"
    );

    let button = cx
        .debug_bounds("shelf-unlock-gesture")
        .expect("the dropdown is drawn");
    click_at(cx, button.center());
    let popup = cx.update(|_, cx| crate::popup::open_popups(cx));
    assert_eq!(popup.len(), 1, "the list opened in its own window");
    let mut list = VisualTestContext::from_window(popup[0].into(), &cx.cx);
    assert!(
        list.debug_bounds("shelf-unlock-gesture-2").is_some(),
        "all three choices are listed"
    );
    assert!(
        list.debug_bounds("shelf-unlock-gesture-3").is_none(),
        "no fourth choice"
    );
    let option = list
        .debug_bounds("shelf-unlock-gesture-1")
        .expect("Double-click is listed");
    click_at(&mut list, option.center());
    assert_eq!(
        settings(cx).shelf_unlock_gesture,
        ShelfUnlockGesture::Double
    );
}

/// Sets the idle auto-lock delay, as the Settings dropdown does. Unlike `set_gesture` this does
/// not run the executor afterwards, so a test can look at the armed timer before it fires.
fn set_idle(cx: &mut VisualTestContext, idle: ShelfIdleLock) {
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.shelf_idle_lock = idle, cx);
        });
    });
}

fn idle_armed(cx: &mut VisualTestContext) -> bool {
    cx.update(|_, cx| ShelfStore::global(cx).read(cx).idle_armed_for_test())
}

fn idle_deadline(cx: &mut VisualTestContext) -> Option<Instant> {
    cx.update(|_, cx| ShelfStore::global(cx).read(cx).idle_deadline_for_test())
}

fn last_input(cx: &mut VisualTestContext) -> Instant {
    cx.update(|_, cx| ShelfStore::global(cx).read(cx).last_input_for_test())
}

/// The shelf's own parts of the idle auto-lock: an armed deadline moved by input, then the seal
/// when it is reached (the test executor jumps its clock to the timer).
#[gpui::test]
fn input_moves_the_idle_deadline_and_the_shelf_waits_for_it(cx: &mut TestAppContext) {
    let (_ws, _view, _fs, _shell, cx) = sealed(cx);
    let idle = Duration::from_secs(180);
    cx.update(|_, cx| {
        ShelfStore::global(cx).update(cx, |s, cx| {
            s.unlock(cx);
            s.arm_idle(Some(idle), cx);
        });
    });
    let first = idle_deadline(cx).expect("armed by unlocking");
    assert!(!locked(cx));

    // Input an minute in pushes the deadline forward by that minute; nothing fires early.
    cx.executor().advance_clock(Duration::from_secs(60));
    cx.update(|_, cx| {
        ShelfStore::global(cx).update(cx, |s, cx| s.note_input(Some(idle), cx));
    });
    let moved = idle_deadline(cx).expect("still armed");
    assert!(moved > first, "input moved the deadline");
    assert!(!locked(cx), "input keeps the shelf open");

    // No more input: the test clock runs to the moved deadline and the shelf seals itself.
    cx.executor().advance_clock(Duration::from_secs(240));
    assert!(locked(cx), "the idle timer sealed the shelf");
}

/// The setting end to end through the workspace: unlocking with "3 minutes" arms the idle lock,
/// and with no further input the shelf seals itself again, every item still held and hidden.
#[gpui::test]
fn an_unlocked_shelf_locks_itself_after_the_idle_time(cx: &mut TestAppContext) {
    let (ws, _view, _fs, _shell, cx) = sealed(cx);
    set_idle(cx, ShelfIdleLock::Min3);
    pick(&ws, cx, t!("shelf.unlock").into_owned());
    let open = wait_dialog(&ws, cx, true).expect("the dialog opens");
    enter(&open, cx, "hunter2");
    wait_dialog(&ws, cx, false);
    // The timer waits the whole setting (minutes): jump the test clock onto it.
    cx.executor().advance_clock(Duration::from_secs(3 * 60));
    wait_state(cx, "the shelf to seal itself", |cx| locked(cx));
    assert_eq!(items_on_shelf(cx), 2, "the items are held, hidden");
    open_shelf(&ws, cx);
    assert!(
        cx.debug_bounds("shelf-locked").is_some(),
        "the locked placeholder"
    );
    assert!(cx.debug_bounds("shelf-item-0").is_none(), "no item row");
}

/// The idle auto-lock folds the shelf's group: the items and the padlock row go with it while the
/// heading stays, and a click on the heading opens it again on the padlock — the way in.
#[gpui::test]
fn the_idle_lock_folds_the_shelf_group(cx: &mut TestAppContext) {
    let (ws, _view, _fs, _shell, cx) = sealed(cx);
    set_idle(cx, ShelfIdleLock::Min3);
    pick(&ws, cx, t!("shelf.unlock").into_owned());
    let open = wait_dialog(&ws, cx, true).expect("the dialog opens");
    enter(&open, cx, "hunter2");
    wait_dialog(&ws, cx, false);
    // Unlocking opened the group: the items are out without another click.
    refresh(cx);
    assert!(
        cx.debug_bounds("shelf-item-0").is_some(),
        "the shelf is open on its items"
    );

    cx.executor().advance_clock(Duration::from_mins(3));
    wait_state(cx, "the shelf to seal itself", locked);
    refresh(cx);
    assert!(
        cx.debug_bounds("shelf-row").is_some(),
        "the heading stays in place"
    );
    assert!(
        cx.debug_bounds("shelf-item-0").is_none(),
        "the items folded away"
    );
    assert!(
        cx.debug_bounds("shelf-locked").is_none(),
        "the padlock row folded away too"
    );

    // The folded heading still opens on the padlock: nothing about the way in changed.
    open_shelf(&ws, cx);
    assert!(
        cx.debug_bounds("shelf-locked").is_some(),
        "a click opens it on the padlock"
    );
}

/// "Lock now" is a click on the row: it keeps the group open and puts the padlock row where the
/// items were, unlike the idle lock, which folds the group away.
#[gpui::test]
fn locking_now_keeps_the_group_open_on_the_padlock(cx: &mut TestAppContext) {
    let (ws, _view, _fs, _shell, cx) = sealed(cx);
    pick(&ws, cx, t!("shelf.unlock").into_owned());
    let open = wait_dialog(&ws, cx, true).expect("the dialog opens");
    enter(&open, cx, "hunter2");
    wait_dialog(&ws, cx, false);
    // Unlocking opened it; "Lock now" keeps that group open on the padlock.
    refresh(cx);
    assert!(cx.debug_bounds("shelf-item-0").is_some());

    pick(&ws, cx, t!("shelf.lock").into_owned());
    assert!(locked(cx));
    refresh(cx);
    assert!(
        cx.debug_bounds("shelf-locked").is_some(),
        "the padlock row answers the click"
    );
    assert!(cx.debug_bounds("shelf-item-0").is_none(), "no item row");
}

/// With the setting off, unlocking arms nothing; turning it on arms the timer without firing it;
/// turning it off again stops it before anything fires.
#[gpui::test]
fn the_setting_arms_and_stops_the_timer(cx: &mut TestAppContext) {
    let (ws, _view, _fs, _shell, cx) = sealed(cx);
    set_idle(cx, ShelfIdleLock::Off);
    pick(&ws, cx, t!("shelf.unlock").into_owned());
    let open = wait_dialog(&ws, cx, true).expect("the dialog opens");
    enter(&open, cx, "hunter2");
    wait_dialog(&ws, cx, false);
    assert!(!locked(cx));
    assert!(!idle_armed(cx), "off arms nothing");

    set_idle(cx, ShelfIdleLock::Min10);
    assert!(idle_armed(cx), "turning it on arms the timer");
    assert!(!locked(cx), "arming is not firing");

    set_idle(cx, ShelfIdleLock::Off);
    assert!(!idle_armed(cx), "turning it off stops the timer");
    cx.run_until_parked();
    assert!(!locked(cx), "nothing left to fire");
}

/// Input in a window moves the last-input clock and, on a locked shelf, arms nothing.
#[gpui::test]
fn input_in_a_window_resets_the_idle_clock(cx: &mut TestAppContext) {
    let (ws, _view, _fs, _shell, cx) = sealed(cx);
    set_idle(cx, ShelfIdleLock::Min3);
    assert!(!idle_armed(cx), "a locked shelf arms nothing");
    let before = last_input(cx);
    cx.executor().advance_clock(Duration::from_secs(5));
    cx.simulate_mouse_move(
        gpui::point(gpui::px(300.), gpui::px(200.)),
        None,
        Modifiers::none(),
    );
    assert!(last_input(cx) > before, "mouse input moved the idle clock");
    assert!(!idle_armed(cx));
    let _ = ws;
}

/// The Settings page's Shelf group lists the five idle times and picking one sets the setting.
#[gpui::test]
fn the_settings_page_offers_the_idle_times(cx: &mut TestAppContext) {
    use crate::popup::{Monitor, ScreenRect};
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\s", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\s");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\s"));
    start(cx, &[(r"C:\s\a.txt", false)], Some("hunter2"));
    let scale = cx.update(|window, _| window.scale_factor());
    crate::popup::set_test_monitors(vec![Monitor {
        bounds: ScreenRect::new(0, 0, 8000, 6000),
        work: ScreenRect::new(0, 0, 8000, 6000),
        scale,
    }]);
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(3000.)));
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        ws.settings_category_for_test(&t!("settings.files"), cx);
    });
    cx.run_until_parked();
    assert_eq!(settings(cx).shelf_idle_lock, ShelfIdleLock::Off, "off");

    let button = cx
        .debug_bounds("shelf-idle-lock")
        .expect("the dropdown is drawn");
    click_at(cx, button.center());
    let popup = cx.update(|_, cx| crate::popup::open_popups(cx));
    assert_eq!(popup.len(), 1, "the list opened in its own window");
    let mut list = VisualTestContext::from_window(popup[0].into(), &cx.cx);
    assert!(
        list.debug_bounds("shelf-idle-lock-4").is_some(),
        "all five choices are listed"
    );
    assert!(
        list.debug_bounds("shelf-idle-lock-5").is_none(),
        "no sixth choice"
    );
    let option = list
        .debug_bounds("shelf-idle-lock-1")
        .expect("3 minutes is listed");
    click_at(&mut list, option.center());
    assert_eq!(settings(cx).shelf_idle_lock, ShelfIdleLock::Min3);
}

/// The locked "enter the password" tip explains the single-click default, and stays out of sight
/// once a double or triple click is chosen: on the row and on the placeholder alike.
#[gpui::test]
fn the_locked_hint_follows_the_unlock_gesture(cx: &mut TestAppContext) {
    let (ws, _view, _fs, _shell, cx) = sealed(cx);
    refresh(cx);
    let row = cx
        .debug_bounds("shelf-row")
        .expect("the shelf's row is drawn")
        .center();
    // Single click (the default): hovering the locked row explains itself.
    cx.simulate_mouse_move(row, None, Modifiers::none());
    cx.executor().advance_clock(Duration::from_millis(800));
    refresh(cx);
    assert!(
        cx.debug_bounds("tooltip-card").is_some(),
        "the tip, with the single-click default"
    );

    // Choose double click: the same hover shows nothing.
    cx.simulate_mouse_move(
        gpui::point(gpui::px(4.), gpui::px(4.)),
        None,
        Modifiers::none(),
    );
    refresh(cx);
    assert!(cx.debug_bounds("tooltip-card").is_none());
    set_gesture(cx, ShelfUnlockGesture::Double);
    refresh(cx);
    cx.simulate_mouse_move(row, None, Modifiers::none());
    cx.executor().advance_clock(Duration::from_millis(800));
    refresh(cx);
    assert!(
        cx.debug_bounds("tooltip-card").is_none(),
        "no tip for double-click"
    );

    // The placeholder (opened through the keyboard's toggle) has no tip either.
    cx.simulate_mouse_move(
        gpui::point(gpui::px(4.), gpui::px(4.)),
        None,
        Modifiers::none(),
    );
    refresh(cx);
    open_shelf(&ws, cx);
    let placeholder = cx
        .debug_bounds("shelf-locked")
        .expect("the locked placeholder")
        .center();
    cx.simulate_mouse_move(placeholder, None, Modifiers::none());
    cx.executor().advance_clock(Duration::from_millis(800));
    refresh(cx);
    assert!(
        cx.debug_bounds("tooltip-card").is_none(),
        "no tip on the placeholder either"
    );
}
