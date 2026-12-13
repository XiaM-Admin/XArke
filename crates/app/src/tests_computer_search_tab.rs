//! GPUI tests for the computer search tab ("整機搜尋"): choosing the whole PC in a folder pane
//! opens one search tab per window, reuses it afterwards and leaves the folder pane alone;
//! cycling back to a folder scope returns the search there (`workspace.rs`, `explorer_scope.rs`,
//! `explorer.rs`).

use super::*;
use crate::everything::EverythingItem;
use crate::everything::EverythingVariant::V14;
use crate::everything::fake::FakeEverything;
use crate::explorer::scope::{PanelItem, Scope};
use crate::global_search::{EverythingState, GlobalSearch, Roots};
use arke_core::index_query::Facet;
use gpui::AppContext as _;

fn p(path: &str) -> PathBuf {
    PathBuf::from(path)
}

/// One item as Everything's IPC reply describes it: every item the fake returns is visible.
fn item(path: &str, is_dir: bool) -> EverythingItem {
    EverythingItem {
        path: PathBuf::from(path),
        is_dir,
        size: if is_dir { 0 } else { 16 },
        modified: None,
        attributes: 0,
    }
}

/// A window on `start` with Everything answering the whole PC from `fake` (`Roots::Fixed`, so
/// nothing reaches the PC).
fn setup_with_everything<'a>(
    cx: &'a mut TestAppContext,
    start: &str,
    fake: FakeEverything,
) -> (
    Entity<Workspace>,
    Arc<FakeEverything>,
    Entity<GlobalSearch>,
    &'a mut VisualTestContext,
) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\t", 1);
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, Arc::clone(&fs), Arc::clone(&shell), start);
    let source = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &source, "load", loaded(start));
    let fake = Arc::new(fake);
    let global = cx.update(|_, cx| {
        GlobalSearch::init_with_backend(
            fs as Arc<dyn arke_core::Fs>,
            shell as Arc<dyn Shell>,
            Roots::Fixed(vec![PathBuf::from(r"C:\")]),
            None,
            Arc::clone(&fake) as Arc<dyn crate::everything::Backend>,
            cx,
        )
    });
    (ws, fake, global, cx)
}

/// Waits for the scripted client's state: its probes and the database poller run on threads.
fn wait_for_state(
    cx: &mut VisualTestContext,
    global: &Entity<GlobalSearch>,
    what: &str,
    pred: impl Fn(EverythingState) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        cx.run_until_parked();
        let state = cx.read_entity(global, |g, _| g.everything_state());
        if pred(state) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Handles the reports the search's threads sent that the UI thread hasn't picked up yet.
fn settle(cx: &mut VisualTestContext) {
    for _ in 0..10 {
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn titles(ws: &Entity<Workspace>, cx: &mut VisualTestContext) -> Vec<String> {
    ws.update(cx, |ws, cx| ws.tab_titles_for_test(cx))
}

/// The box has the cursor.
fn box_focused(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> bool {
    cx.update(|window, cx| view.read(cx).filter_focused_for_test(window, cx))
}

/// AC1: the whole PC chosen in a folder pane opens the search tab right after it, with the typed
/// text, the cursor in its box, and the folder pane back on its listing.
#[gpui::test]
fn choosing_this_pc_opens_the_search_tab_beside_the_folder(cx: &mut TestAppContext) {
    let hit = r"C:\tools\report.txt";
    let (ws, fake, global, cx) = setup_with_everything(
        cx,
        r"C:\t",
        FakeEverything::new(&[V14])
            .live(V14, true)
            .answers(vec![item(hit, false)]),
    );
    let source = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_for_state(cx, &global, "Everything ready", |state| {
        state == EverythingState::Ready
    });
    // The folder pane filters its own folder first: Ctrl+K hands the text to the search tab.
    cx.dispatch_action(FocusFilter);
    cx.simulate_input("report");
    cx.run_until_parked();
    assert_eq!(source.update(cx, |v, _| v.query.clone()), "report");

    cx.simulate_keystrokes("ctrl-k");
    cx.run_until_parked();
    assert_eq!(
        titles(&ws, cx),
        ["t".to_string(), t!("tab.computer_search").to_string()]
    );
    assert_eq!(
        ws.update(cx, |ws, _| ws.active),
        1,
        "the search tab is open"
    );
    let search = ws.update(cx, |ws, _| ws.active_view().clone());
    assert!(search.update(cx, |v, _| v.is_computer_page()));
    assert_eq!(
        search.update(cx, |v, _| v.query.clone()),
        "report",
        "the typed text came along"
    );
    assert_eq!(
        ws.update(cx, |ws, cx| ws.window_title(cx)),
        format!("{} - Xarke", t!("tab.computer_search")),
        "the window title names the search"
    );
    assert!(box_focused(&search, cx), "the search box has the cursor");

    // The pane it came from is a folder pane again, with nothing left in its box.
    source.update(cx, |v, _| {
        assert_eq!(v.scope(), Scope::Here);
        assert!(v.query.is_empty());
        assert!(!v.search_mode);
        assert!(v.search_results.is_none());
    });

    wait_until(cx, &search, "the Everything hit", |v| {
        final_hits(v) == [hit]
    });
    assert_eq!(fake.queries().len(), 1, "only the search tab asked");
}

/// Tab is the scope key: each press switches and leaves the keyboard in the box. Onto "this PC"
/// it opens the search tab exactly like a click, with the typed text; onto "this folder" it
/// hands the text back to the folder tab.
#[gpui::test]
fn tab_cycling_onto_this_pc_opens_the_search_tab(cx: &mut TestAppContext) {
    let (ws, _, global, cx) =
        setup_with_everything(cx, r"C:\t", FakeEverything::new(&[V14]).live(V14, true));
    let source = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_for_state(cx, &global, "Everything ready", |state| {
        state == EverythingState::Ready
    });
    cx.dispatch_action(FocusFilter);
    cx.simulate_input("report");
    cx.run_until_parked();

    cx.simulate_keystrokes("tab");
    cx.run_until_parked();
    assert_eq!(
        source.update(cx, |v, _| v.scope()),
        Scope::Subfolders,
        "Tab applied subfolders"
    );
    assert_eq!(titles(&ws, cx).len(), 1, "still the folder tab alone");
    assert!(box_focused(&source, cx), "the box keeps the keys");

    cx.simulate_keystrokes("tab");
    cx.run_until_parked();
    assert_eq!(
        titles(&ws, cx),
        ["t".to_string(), t!("tab.computer_search").to_string()]
    );
    assert_eq!(
        ws.update(cx, |ws, _| ws.active),
        1,
        "the search tab is open"
    );
    let search = ws.update(cx, |ws, _| ws.active_view().clone());
    assert!(search.update(cx, |v, _| v.is_computer_page()));
    assert_eq!(search.update(cx, |v, _| v.query.clone()), "report");
    assert!(box_focused(&search, cx), "the search box has the cursor");
    source.update(cx, |v, _| {
        assert_eq!(v.scope(), Scope::Here);
        assert!(v.query.is_empty(), "the text was handed over");
    });

    // Tab on the page's box: the next scope is "this folder", which hands the text back.
    cx.simulate_keystrokes("tab");
    cx.run_until_parked();
    assert_eq!(
        ws.update(cx, |ws, _| ws.active),
        0,
        "back on the folder tab"
    );
    source.update(cx, |v, _| {
        assert_eq!(v.scope(), Scope::Here);
        assert_eq!(v.query, "report", "the text came back");
    });
    assert!(box_focused(&source, cx), "the box has the cursor");
}

/// R1: tabs never go among the pinned ones. Asked from a pinned tab, the search tab opens after
/// the whole pinned group.
#[gpui::test]
fn the_search_tab_opens_after_the_pinned_tabs(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    for dir in [r"C:\a", r"C:\b", r"C:\c"] {
        fs.insert_many(dir, 1);
    }
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a");
    let first = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &first, "load", loaded(r"C:\a"));
    for at in [1, 2] {
        ws.update_in(cx, |ws, window, cx| {
            ws.open_tab(
                p(if at == 1 { r"C:\b" } else { r"C:\c" }),
                at,
                true,
                window,
                cx,
            );
        });
        let view = ws.update(cx, |ws, _| ws.active_view().clone());
        wait_until(cx, &view, "the new tab", |v| {
            v.model.as_ref().is_some_and(|m| m.complete)
        });
    }
    ws.update(cx, |ws, cx| {
        ws.toggle_pin(0, cx);
        ws.toggle_pin(1, cx);
    });
    cx.run_until_parked();
    ws.update_in(cx, |ws, window, cx| ws.activate(0, window, cx));
    cx.run_until_parked();

    cx.simulate_keystrokes("ctrl-k");
    cx.run_until_parked();
    assert_eq!(
        titles(&ws, cx),
        [
            "a".to_string(),
            "b".to_string(),
            t!("tab.computer_search").to_string(),
            "c".to_string()
        ],
        "the search tab landed after the pinned group"
    );
    assert_eq!(ws.update(cx, |ws, _| ws.active), 2);
}

/// AC2: asking again focuses the one search tab, replaces its query, and an empty request (Ctrl+K
/// with nothing typed) only takes the cursor there, dismissing a page that covers it.
#[gpui::test]
fn the_search_tab_is_reused_and_keeps_its_query(cx: &mut TestAppContext) {
    let hit = r"C:\tools\report.txt";
    let (ws, _, global, cx) = setup_with_everything(
        cx,
        r"C:\t",
        FakeEverything::new(&[V14])
            .live(V14, true)
            .answers(vec![item(hit, false)]),
    );
    wait_for_state(cx, &global, "Everything ready", |state| {
        state == EverythingState::Ready
    });
    cx.dispatch_action(FocusFilter);
    cx.simulate_input("one");
    cx.simulate_keystrokes("ctrl-k");
    cx.run_until_parked();
    let search = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &search, "the first query", |v| v.query == "one");
    assert_eq!(titles(&ws, cx).len(), 2);

    // Another folder pane asks with its own text: the same tab comes forward.
    ws.update_in(cx, |ws, window, cx| {
        ws.open_tab(p(r"C:\t"), 0, true, window, cx);
    });
    let other = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &other, "the other folder tab", |v| {
        v.current_path() == Some(Path::new(r"C:\t"))
    });
    let open_tabs = titles(&ws, cx).len();
    assert_eq!(open_tabs, 3);
    cx.dispatch_action(FocusFilter);
    cx.simulate_input("two");
    cx.simulate_keystrokes("ctrl-k");
    cx.run_until_parked();
    assert_eq!(titles(&ws, cx).len(), open_tabs, "no second search tab");
    let search = ws.update(cx, |ws, _| ws.active_view().clone());
    assert!(search.update(cx, |v, _| v.is_computer_page()));
    assert_eq!(search.update(cx, |v, _| v.query.clone()), "two");
    assert!(box_focused(&search, cx));

    // Home over the search tab steps aside for an empty Ctrl+K: the query stays.
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| ws.open_home_for_test(false, window, cx));
    });
    cx.run_until_parked();
    assert!(ws.update(cx, |ws, _| ws.shown_page_for_test()).is_some());
    ws.update_in(cx, |ws, window, cx| ws.activate(0, window, cx));
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-k");
    cx.run_until_parked();
    let shown = ws.update(cx, |ws, _| ws.active_view().clone());
    assert_eq!(shown.entity_id(), search.entity_id(), "the search tab");
    assert_eq!(
        ws.update(cx, |ws, _| ws.shown_page_for_test()),
        None,
        "Home stepped aside"
    );
    assert_eq!(
        search.update(cx, |v, _| v.query.clone()),
        "two",
        "nothing typed: the query stays"
    );
    assert!(box_focused(&search, cx));
    assert_ne!(
        other.entity_id(),
        search.entity_id(),
        "the folder tab isn't the search tab"
    );
}

/// The search page has the scope row too: its folder scopes hand the search back to the pane
/// that asked, with the text, so the cycle reaches all three scopes and the page again.
#[gpui::test]
fn the_scope_row_cycles_back_to_the_folder_that_asked(cx: &mut TestAppContext) {
    let (ws, _, global, cx) =
        setup_with_everything(cx, r"C:\t", FakeEverything::new(&[V14]).live(V14, true));
    wait_for_state(cx, &global, "Everything ready", |state| {
        state == EverythingState::Ready
    });
    let source = ws.update(cx, |ws, _| ws.active_view().clone());
    cx.dispatch_action(FocusFilter);
    cx.simulate_keystrokes("ctrl-k");
    cx.run_until_parked();
    let search = ws.update(cx, |ws, _| ws.active_view().clone());
    assert!(search.update(cx, |v, _| v.is_computer_page()));
    assert_ne!(
        source.entity_id(),
        search.entity_id(),
        "the folder tab isn't the search tab"
    );

    let rows = search.update(cx, |v, cx| v.panel_rows(cx));
    assert_eq!(rows[0].len(), 3, "the three scopes: {rows:?}");
    assert!(
        rows[0].iter().all(|i| matches!(i, PanelItem::Scope(_))),
        "the scope row comes first: {rows:?}"
    );
    assert!(
        matches!(rows[1].first(), Some(PanelItem::Filter(Facet::Type))),
        "the filters come next: {rows:?}"
    );
    // Everything answers, so the panel offers no index controls above them.
    assert_eq!(
        search.update(cx, |_, cx| Explorer::index_controls_for_test(cx)),
        0
    );

    // Alt+Down opens the panel; the arrows reach the filters from the scope row.
    cx.simulate_keystrokes("alt-down");
    cx.run_until_parked();
    let (panel, at, menu) =
        cx.update(|window, cx| search.update(cx, |v, _| v.panel_state_for_test(window)));
    assert!(panel, "the keys are in the panel");
    assert_eq!(at, PanelItem::Scope(Scope::Computer), "the selected scope");
    assert_eq!(menu, None);
    cx.simulate_keystrokes("down");
    let (_, at, _) =
        cx.update(|window, cx| search.update(cx, |v, _| v.panel_state_for_test(window)));
    assert_eq!(
        at,
        PanelItem::Filter(Facet::Date),
        "filters keep the column"
    );
    cx.simulate_keystrokes("left");
    let (_, at, _) =
        cx.update(|window, cx| search.update(cx, |v, _| v.panel_state_for_test(window)));
    assert_eq!(at, PanelItem::Filter(Facet::Size), "filters are reachable");

    // Shift+Tab is the scope key: back a scope (subfolders), searched in the folder tab that
    // asked.
    cx.simulate_keystrokes("shift-tab");
    cx.run_until_parked();
    assert_eq!(
        ws.update(cx, |ws, _| ws.active),
        0,
        "back on the folder tab"
    );
    source.update(cx, |v, _| {
        assert_eq!(v.scope(), Scope::Subfolders);
        assert!(v.query.is_empty(), "the box it asked from was empty");
    });
    assert!(box_focused(&source, cx), "the box has the cursor");

    // Tab from the box: subfolders -> this PC brings the same page forward.
    cx.simulate_keystrokes("tab");
    cx.run_until_parked();
    assert_eq!(ws.update(cx, |ws, _| ws.active), 1, "the page is reused");
    let again = ws.update(cx, |ws, _| ws.active_view().clone());
    assert_eq!(
        again.entity_id(),
        search.entity_id(),
        "the same search page"
    );
    // And Tab on the page's box: this PC -> this folder, handing the search back.
    cx.simulate_keystrokes("tab");
    cx.run_until_parked();
    assert_eq!(ws.update(cx, |ws, _| ws.active), 0, "and back again");
    source.update(cx, |v, _| assert_eq!(v.scope(), Scope::Here));
    assert_eq!(titles(&ws, cx).len(), 2, "no extra tabs");
}

/// AC4: Esc clears the box and the results in place, the prompt showing with the backend ready,
/// and an answer still on its way cannot bring the old results back.
#[gpui::test]
fn escape_clears_the_search_page_and_a_pending_answer_cannot_bring_it_back(
    cx: &mut TestAppContext,
) {
    let hit = r"C:\tools\report.txt";
    let (ws, _, global, cx) = setup_with_everything(
        cx,
        r"C:\t",
        FakeEverything::new(&[V14])
            .live(V14, true)
            .answers(vec![item(hit, false)]),
    );
    wait_for_state(cx, &global, "Everything ready", |state| {
        state == EverythingState::Ready
    });
    cx.dispatch_action(FocusFilter);
    cx.simulate_input("report");
    cx.simulate_keystrokes("ctrl-k");
    let search = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &search, "the hit", |v| final_hits(v) == [hit]);
    let before = search.update(cx, |v, _| v.global_serial_for_test());

    // A query on its way when Esc lands: its answer must not come back.
    cx.simulate_input("s");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(search.update(cx, |v, _| v.query.clone()), "");
    assert!(
        search.update(cx, |v, _| v.search_results.is_none()),
        "the old results went"
    );
    assert!(
        search.update(cx, |v, _| v.global_serial_for_test()) > before,
        "the pending query is invalidated"
    );
    assert_eq!(
        search.update(cx, |v, cx| v.computer_notice_for_test(cx)),
        Some(crate::explorer::scope::ComputerNotice::Prompt),
        "the prompt, the backend being ready"
    );
    settle(cx);
    assert!(
        search.update(cx, |v, _| v.search_results.is_none()),
        "the late answer was dropped"
    );
    assert_eq!(
        search.update(cx, |v, cx| v.computer_notice_for_test(cx)),
        Some(crate::explorer::scope::ComputerNotice::Prompt)
    );
    assert!(
        search.update(cx, |v, _| v.is_computer_page()),
        "still the search"
    );
}

/// AC4: opening a folder result turns the unpinned search tab into a folder tab; the title
/// follows the folder.
#[gpui::test]
fn opening_a_folder_result_leaves_the_search_page(cx: &mut TestAppContext) {
    let folder = r"C:\tools\reports";
    let fs = FakeFs::new();
    fs.insert_many(r"C:\t", 1);
    fs.insert_many(folder, 1);
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, Arc::clone(&fs), Arc::clone(&shell), r"C:\t");
    let source = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &source, "load", loaded(r"C:\t"));
    let fake = Arc::new(
        FakeEverything::new(&[V14])
            .live(V14, true)
            .answers(vec![item(folder, true)]),
    );
    let global = cx.update(|_, cx| {
        GlobalSearch::init_with_backend(
            fs as Arc<dyn arke_core::Fs>,
            shell as Arc<dyn Shell>,
            Roots::Fixed(vec![PathBuf::from(r"C:\")]),
            None,
            Arc::clone(&fake) as Arc<dyn crate::everything::Backend>,
            cx,
        )
    });
    wait_for_state(cx, &global, "Everything ready", |state| {
        state == EverythingState::Ready
    });
    cx.dispatch_action(FocusFilter);
    cx.simulate_input("reports");
    cx.simulate_keystrokes("ctrl-k");
    let search = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &search, "the folder hit", |v| final_hits(v) == [folder]);
    assert_eq!(ws.update(cx, |ws, _| ws.tab_views().count()), 2);

    cx.simulate_keystrokes("down");
    cx.simulate_keystrokes("enter");
    wait_until(cx, &search, "the folder opens in place", loaded(folder));
    assert!(
        !search.update(cx, |v, _| v.is_computer_page()),
        "a plain folder pane again"
    );
    assert_eq!(search.update(cx, |v, _| v.scope()), Scope::Here);
    assert_eq!(
        titles(&ws, cx),
        ["t".to_string(), "reports".to_string()],
        "the title follows the folder"
    );
    assert_eq!(ws.update(cx, |ws, _| ws.active), 1, "the same tab");
}

/// AC5: `arke.exe --search` opens (or reuses) the search tab with the CLI text and leaves the
/// folder pane it was asked from on its own query and scope.
#[gpui::test]
fn search_computer_opens_or_reuses_the_search_tab(cx: &mut TestAppContext) {
    let (ws, _, global, cx) =
        setup_with_everything(cx, r"C:\t", FakeEverything::new(&[V14]).live(V14, true));
    wait_for_state(cx, &global, "Everything ready", |state| {
        state == EverythingState::Ready
    });
    let source = ws.update(cx, |ws, _| ws.active_view().clone());
    cx.dispatch_action(FocusFilter);
    cx.simulate_input("own");
    cx.run_until_parked();
    // A page over the folder steps aside for the request.
    cx.update(|window, cx| {
        ws.update(cx, |ws, cx| ws.open_home_for_test(false, window, cx));
    });
    cx.run_until_parked();
    assert!(ws.update(cx, |ws, _| ws.shown_page_for_test()).is_some());

    ws.update_in(cx, |ws, window, cx| {
        ws.search_computer("report".to_string(), window, cx);
    });
    cx.run_until_parked();
    assert_eq!(
        ws.update(cx, |ws, _| ws.shown_page_for_test()),
        None,
        "Home stepped aside"
    );
    assert_eq!(
        titles(&ws, cx),
        ["t".to_string(), t!("tab.computer_search").to_string()]
    );
    let search = ws.update(cx, |ws, _| ws.active_view().clone());
    assert_eq!(search.update(cx, |v, _| v.query.clone()), "report");
    assert!(box_focused(&search, cx));
    // The text came from the command line: that pane keeps what it had.
    source.update(cx, |v, _| {
        assert_eq!(v.query, "own");
        assert_eq!(v.scope(), Scope::Here);
    });

    // Asked again: the one search tab, with the new text.
    ws.update_in(cx, |ws, window, cx| ws.activate(0, window, cx));
    cx.run_until_parked();
    ws.update_in(cx, |ws, window, cx| {
        ws.search_computer("second".to_string(), window, cx);
    });
    cx.run_until_parked();
    assert_eq!(titles(&ws, cx).len(), 2, "no second search tab");
    assert_eq!(search.update(cx, |v, _| v.query.clone()), "second");
    assert_eq!(ws.update(cx, |ws, _| ws.active), 1);
    source.update(cx, |v, _| assert_eq!(v.query, "own"));
}

/// R5: the search tab keeps its folder underneath without being that folder's tab: opening it
/// still gets an ordinary folder tab (or the one already on it).
#[gpui::test]
fn one_tab_per_folder_skips_the_search_tab(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_many(r"C:\solo", 1);
    fs.insert_many(r"C:\other", 1);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\solo");
    let source = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &source, "load", loaded(r"C:\solo"));
    cx.simulate_keystrokes("ctrl-k");
    cx.run_until_parked();
    assert_eq!(
        titles(&ws, cx),
        ["solo".to_string(), t!("tab.computer_search").to_string()]
    );
    let search = ws.update(cx, |ws, _| ws.active_view().clone());
    assert!(search.update(cx, |v, _| v.is_computer_page()));
    assert_eq!(
        search.update(cx, |v, _| v.display_path().map(Path::to_path_buf)),
        Some(p(r"C:\solo")),
        "it sits on the folder it was asked from"
    );

    // The folder tab moves elsewhere: the search page is now the only pane on C:\solo.
    ws.update_in(cx, |ws, window, cx| ws.activate(0, window, cx));
    cx.run_until_parked();
    source.update(cx, |v, cx| v.navigate(p(r"C:\other"), NavKind::New, cx));
    wait_until(cx, &source, "the folder tab moves", loaded(r"C:\other"));

    ws.update_in(cx, |ws, window, cx| {
        ws.open_folder_tab(p(r"C:\solo"), 1, true, window, cx);
    });
    cx.run_until_parked();
    assert_eq!(
        titles(&ws, cx),
        [
            "other".to_string(),
            "solo".to_string(),
            t!("tab.computer_search").to_string()
        ],
        "a plain folder tab for the folder, not the search tab"
    );
    let opened = ws.update(cx, |ws, _| ws.active_view().clone());
    assert!(
        !opened.update(cx, |v, _| v.is_computer_page()),
        "the folder tab, not the search page"
    );
    assert!(
        search.update(cx, |v, _| v.is_computer_page()),
        "the search page stays open"
    );

    // Asked again: the folder tab that is open comes forward, nothing piles up.
    ws.update_in(cx, |ws, window, cx| {
        ws.open_folder_tab(p(r"C:\solo"), 0, true, window, cx);
    });
    cx.run_until_parked();
    assert_eq!(titles(&ws, cx).len(), 3);
    assert_eq!(ws.update(cx, |ws, _| ws.active), 1);
}

/// The search page's path bar follows the highlighted result: a file shows its folder (the full
/// path, one piece), moving the highlight moves it, and a cleared query shows the folder the tab
/// sits on again.
#[gpui::test]
fn the_path_bar_follows_the_selected_result(cx: &mut TestAppContext) {
    let hits = [r"C:\tools\report.txt", r"C:\media\report-old.txt"];
    let (ws, _, global, cx) = setup_with_everything(
        cx,
        r"C:\t",
        FakeEverything::new(&[V14])
            .live(V14, true)
            .answers(hits.iter().map(|h| item(h, false)).collect()),
    );
    wait_for_state(cx, &global, "Everything ready", |state| {
        state == EverythingState::Ready
    });
    cx.dispatch_action(FocusFilter);
    cx.simulate_input("report");
    cx.simulate_keystrokes("ctrl-k");
    let search = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &search, "both hits", |v| final_hits(v).len() == 2);
    let found = search.update(cx, |v, _| final_hits(v));
    let folder_of = |hit: &str| {
        Path::new(hit)
            .parent()
            .expect("a folder")
            .display()
            .to_string()
    };
    let labels = |view: &Entity<Explorer>, cx: &mut VisualTestContext| {
        view.update_in(cx, |v, window, _| v.crumb_labels_for_test(window))
    };
    // The first hit is the highlighted row: the bar names its folder.
    assert_eq!(labels(&search, cx), [folder_of(&found[0])]);

    // Down moves the keyboard into the list (row 0); once more goes to the second hit.
    cx.simulate_keystrokes("down");
    cx.run_until_parked();
    cx.simulate_keystrokes("down");
    cx.run_until_parked();
    assert_eq!(labels(&search, cx), [folder_of(&found[1])]);

    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    let backing = labels(&search, cx);
    assert_eq!(backing.last().map(String::as_str), Some("t"), "{backing:?}");
}
