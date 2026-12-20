//! Search box scope: **this folder** (live filter), **subfolders** (background walk),
//! **this PC** (index).
//!
//! This is the only place to find files; scopes differ only in reach (Ctrl+T is just "go to").
//! While the box has focus the search panel shows below it: where to search, the filters
//! (`explorer_filters.rs`) and, for "this PC", index status (building, live updates, rebuild,
//! background service).
//!
//! Keyboard: Tab and Shift+Tab are the scope keys — from the box, Tab switches to the next scope
//! and keeps the keyboard there, typing on; Alt+Down opens the panel (filters, contents), where
//! the same keys switch the scope and come back to the box. Arrows move inside the panel
//! ([`PanelItem`], [`step`]), Enter or Space activates, Delete removes a filter, Esc closes a
//! menu and then the panel. The computer search page has the row too: its folder scopes hand the
//! search (and the typed text) back to the pane that asked (`workspace.rs`), so the cycle closes.
//! The scopes are a radio group: Left and Right select. Typing goes on into the box.
//!
//! "This PC" reuses the subfolder search result list with an empty root and the full path in `rel`,
//! so open, open location, context menu and preview need no separate code. When Everything is
//! available it answers instead of Arke's own index (`global_search`), and the panel and the
//! context bar say what it is doing instead of counting index items.

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use arke_core::format::format_count;
use arke_core::index_query as iq;
use arke_core::index_query::Facet;
use arke_core::{Entry, EntryKind, SearchHit, SearchResults};
use gpui::{
    AnyElement, App, ClickEvent, Context, Focusable, KeyBinding, KeyDownEvent, MouseButton,
    MouseDownEvent, Pixels, SharedString, Window, actions, anchored, deferred, div, prelude::*,
    svg,
};
use rust_i18n::t;

use super::{Explorer, ExplorerEvent};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::global_search::{EverythingState, Found, GlobalSearch};
use crate::theme::{self, UiFont as _};
use crate::workspace::TooltipBelowExt as _;

actions!(
    explorer,
    [
        PanelEnter,
        PanelUp,
        PanelDown,
        PanelLeft,
        PanelRight,
        PanelHome,
        PanelEnd,
        PanelActivate,
        PanelClose,
        PanelNext,
        PanelPrev,
        PanelClear,
        ScopeNext,
    ]
);

/// Key context of the search panel.
const PANEL_CONTEXT: &str = "SearchPanel";

pub(crate) fn bind_keys(cx: &mut App) {
    let filter = Some("FilterBar");
    let panel = Some(PANEL_CONTEXT);
    cx.bind_keys([
        // Tab in the filter box is the scope key: it switches to the next scope and leaves the
        // keyboard in the box, typing on. Alt+Down opens the panel (filters, contents), where
        // Tab and Shift+Tab switch the scope and come back to the box. Shift+Tab in the box goes
        // to the window's previous stop (`workspace.rs`).
        KeyBinding::new("tab", ScopeNext, filter),
        KeyBinding::new("alt-down", PanelEnter, filter),
        KeyBinding::new("up", PanelUp, panel),
        KeyBinding::new("down", PanelDown, panel),
        KeyBinding::new("left", PanelLeft, panel),
        KeyBinding::new("right", PanelRight, panel),
        KeyBinding::new("home", PanelHome, panel),
        KeyBinding::new("end", PanelEnd, panel),
        KeyBinding::new("enter", PanelActivate, panel),
        KeyBinding::new("space", PanelActivate, panel),
        KeyBinding::new("escape", PanelClose, panel),
        KeyBinding::new("tab", PanelNext, panel),
        KeyBinding::new("shift-tab", PanelPrev, panel),
        KeyBinding::new("delete", PanelClear, panel),
        KeyBinding::new("backspace", PanelClear, panel),
    ]);
}

/// A keyboard stop in the search panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PanelItem {
    Scope(Scope),
    /// "This PC": live updates (background service).
    IndexService,
    /// "This PC": rebuild the index.
    IndexRebuild,
    Filter(Facet),
    ClearFilters,
    Contents,
}

/// A move inside the panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Move {
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    /// Tab: the next row's first item.
    NextRow,
    /// Shift+Tab: the previous row's first item.
    PrevRow,
}

/// Where `mv` from `at` lands in `rows` (non-empty rows, top to bottom); `None` leaves the panel
/// for the box (up from the first row, Tab past the last, Shift+Tab before the first). Left and
/// right stop at the ends of a row; up and down keep the column as far as the row reaches.
pub(crate) fn step(rows: &[Vec<PanelItem>], at: PanelItem, mv: Move) -> Option<PanelItem> {
    let (r, c) = rows
        .iter()
        .enumerate()
        .find_map(|(r, row)| row.iter().position(|i| *i == at).map(|c| (r, c)))?;
    let row = &rows[r];
    let column = |row: &[PanelItem]| row.get(c.min(row.len().saturating_sub(1))).copied();
    match mv {
        Move::Left => row.get(c.saturating_sub(1)).copied(),
        Move::Right => row.get((c + 1).min(row.len() - 1)).copied(),
        Move::Home => row.first().copied(),
        Move::End => row.last().copied(),
        Move::Up => r.checked_sub(1).and_then(|p| column(&rows[p])),
        Move::Down => rows.get(r + 1).map_or(Some(at), |n| column(n)),
        Move::NextRow => rows.get(r + 1).and_then(|n| n.first().copied()),
        Move::PrevRow => r.checked_sub(1).and_then(|p| rows[p].first().copied()),
    }
}

/// Section heading in the panel, with an optional control on the right.
pub(super) fn panel_heading(
    label: impl Into<SharedString>,
    trailing: Option<AnyElement>,
) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(theme::s_8())
        .min_h(theme::s_24())
        .child(
            div()
                .text_size(theme::fs_12())
                .font_weight(theme::FW_STRONG)
                .text_color(theme::text_muted())
                .child(label.into()),
        )
        .children(trailing)
}

/// Max "this PC" results (top matches by score).
const MAX_COMPUTER_HITS: usize = 1_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Scope {
    Here,
    Subfolders,
    Computer,
}

impl Scope {
    const ALL: [Self; 3] = [Self::Here, Self::Subfolders, Self::Computer];

    fn label(self) -> Cow<'static, str> {
        match self {
            Self::Here => t!("scope.here"),
            Self::Subfolders => t!("scope.subfolders"),
            Self::Computer => t!("scope.computer"),
        }
    }

    const fn icon(self) -> Icon {
        match self {
            Self::Here => Icon::Folder,
            Self::Subfolders => Icon::Subfolders,
            Self::Computer => Icon::Drive,
        }
    }

    /// The scope Tab (`forward`) or Shift+Tab moves to: the three cycle in drawn order.
    pub(crate) const fn cycle(self, forward: bool) -> Self {
        match (self, forward) {
            (Self::Here, true) | (Self::Computer, false) => Self::Subfolders,
            (Self::Subfolders, true) | (Self::Here, false) => Self::Computer,
            (Self::Computer, true) | (Self::Subfolders, false) => Self::Here,
        }
    }
}

/// What "this PC" shows in place of the list when there's nothing to list yet
/// ([`Explorer::computer_placeholder`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ComputerNotice {
    /// Whole-PC search is off ([`Explorer::computer_enabled`]).
    Off,
    /// The text has a `content:` term, which this PC can't search.
    Contents,
    /// Nothing typed yet.
    Prompt,
    /// The answer is still coming (`scope.building_hint` under the status text).
    Building,
}

/// Convert index hits to search results: empty root, full path in `rel` (`root.join(rel)` is the
/// path). Similar hits, when looked for, come after the exact ones (#396).
fn to_results(found: Found, generation: arke_core::service::Gen) -> SearchResults {
    let similar = found.similar.as_ref().map_or(0, Vec::len);
    let hits: Vec<Arc<SearchHit>> = found
        .exact
        .into_iter()
        .chain(found.similar.into_iter().flatten())
        .map(|hit| {
            let name = hit.path.file_name().map_or_else(
                || hit.path.display().to_string(),
                |n| n.to_string_lossy().into_owned(),
            );
            let kind = if hit.is_dir {
                EntryKind::Dir
            } else {
                EntryKind::File
            };
            Arc::new(SearchHit {
                rel: Arc::from(hit.path.to_string_lossy().as_ref()),
                entry: Entry::new(name.as_str(), kind, hit.size, hit.modified, 0),
                snippet: None,
            })
        })
        .collect();
    SearchResults {
        generation,
        root: PathBuf::new(),
        matched: u32::try_from(hits.len()).unwrap_or(u32::MAX),
        hits: Arc::new(hits),
        scanned: 0,
        errors: 0,
        searching: false,
        truncated: false,
        contents: false,
        read: 0,
        similar,
    }
}

impl Explorer {
    pub(crate) const fn scope(&self) -> Scope {
        match (self.search_mode, self.search_global) {
            (false, _) => Scope::Here,
            (true, false) => Scope::Subfolders,
            (true, true) => Scope::Computer,
        }
    }

    /// Change scope: keep the typed text and rerun for the new scope.
    ///
    /// This is the local executor: a folder pane's choice goes through [`Self::request_scope`],
    /// which hands the whole PC to the workspace's search tab. A computer search page only sets
    /// "this PC" itself: its folder scopes are handed back by `request_scope`, so reaching this
    /// with one is a bug in the caller.
    pub(crate) fn set_scope(&mut self, scope: Scope, cx: &mut Context<Self>) {
        self.cancel_typeahead();
        if self.computer_page && scope != Scope::Computer {
            return;
        }
        if scope == self.scope() {
            // "Subfolders" again while searching one folder ("Search in this folder"): back to
            // the whole folder shown.
            if scope == Scope::Subfolders && self.search_in.take().is_some() {
                self.search_root = None;
                self.refresh_placeholders(&rust_i18n::locale(), cx);
                self.update_search(cx);
                cx.notify();
            }
            return;
        }
        let global = scope == Scope::Computer;
        // Similar results open (or shown because nothing matched as typed) in one scope stay
        // closed in another until asked for there.
        self.similar_open = None;
        self.similar_fallback = None;
        if self.search_mode && global != self.search_global {
            // Subfolders <-> this PC: old results can't stay.
            self.search.stop();
            self.search_root = None;
            self.search_results = None;
            self.search_cursor = None;
            self.reset_search_pick();
            self.global_task = None;
        }
        self.search_global = global;
        if scope == Scope::Here {
            self.set_search_mode(false, cx);
        } else if self.search_mode {
            self.refresh_placeholders(&rust_i18n::locale(), cx);
            self.update_search(cx);
        } else {
            self.set_search_mode(true, cx);
        }
        cx.notify();
    }

    /// A scope the user picked (the scope row and its keys, the widen buttons, Ctrl+K). "This PC"
    /// in a folder pane asks the workspace to open or reuse the computer search tab, carrying the
    /// typed text over: the search doesn't happen in this pane, which keeps its folder. A folder
    /// scope on the computer search page asks the workspace to take the search back to the pane
    /// that asked, which is how the scope cycle closes. Returns whether the request was handed
    /// over.
    pub(crate) fn request_scope(&mut self, scope: Scope, cx: &mut Context<Self>) -> bool {
        self.cancel_typeahead();
        if scope == Scope::Computer && !self.computer_page {
            cx.emit(ExplorerEvent::ComputerSearch {
                text: self.query.clone(),
            });
            return true;
        }
        if scope != Scope::Computer && self.computer_page {
            cx.emit(ExplorerEvent::LeaveComputerSearch {
                scope,
                text: self.query.clone(),
            });
            return true;
        }
        self.set_scope(scope, cx);
        false
    }

    /// "Search in this folder" on a folder item: a subfolder search rooted at `dir`, with the
    /// cursor in the search box, like VS Code's "Find in Folder". The folder shown stays.
    pub(crate) fn search_in_folder(
        &mut self,
        dir: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The computer search page searches every drive: there is no folder to search in.
        if self.computer_page {
            return;
        }
        let dir = arke_core::remote::canonical(dir);
        let here = self.current_path() == Some(dir.as_path());
        self.search_in = (!here).then_some(dir);
        // Walk again from the new root.
        self.search_root = None;
        if self.scope() == Scope::Subfolders {
            self.refresh_placeholders(&rust_i18n::locale(), cx);
            self.update_search(cx);
        } else {
            self.set_scope(Scope::Subfolders, cx);
        }
        self.panel_cursor = PanelItem::Scope(Scope::Subfolders);
        self.focus_filter_input(window, cx);
    }

    /// The folder "Search in this folder" searches, as its path below the folder shown
    /// (`src\ui`), or its name when it isn't below it.
    pub(crate) fn search_in_name(&self) -> Option<String> {
        let dir = self.search_in.as_ref()?;
        let below = self
            .current_path()
            .and_then(|here| dir.strip_prefix(here).ok())
            .filter(|rel| !rel.as_os_str().is_empty());
        Some(below.map_or_else(
            || {
                if let Some(name) = crate::place_names::shown_name(&self.place_names, dir) {
                    return name;
                }
                dir.file_name().map_or_else(
                    || dir.display().to_string(),
                    |n| n.to_string_lossy().into_owned(),
                )
            },
            |rel| rel.display().to_string(),
        ))
    }

    /// Tests: search the folders below `dir`, so the chip names it.
    #[cfg(test)]
    pub(crate) fn search_in_for_test(&mut self, dir: PathBuf) {
        self.search_in = Some(dir);
    }

    /// Keep focus in the box after a scope change (without selecting all, so typing doesn't
    /// overwrite).
    pub(crate) fn keep_filter_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focus = self.filter_input.read(cx).focus_handle(cx);
        if !focus.is_focused(window) {
            window.focus(&focus, cx);
        }
        cx.notify();
    }

    pub(super) fn bind_scope_actions<E: InteractiveElement>(el: E, cx: &mut Context<Self>) -> E {
        el.on_action(cx.listener(|this, _: &PanelEnter, window, cx| {
            let at = this.panel_first();
            this.focus_panel(at, window, cx);
        }))
        .on_action(cx.listener(|this, _: &ScopeNext, window, cx| {
            if !this.request_scope(this.scope().cycle(true), cx) {
                this.keep_filter_focus(window, cx);
            }
        }))
    }

    /// Keyboard stops of the panel, row by row, as drawn. The scope row is always there: on the
    /// computer search page its folder scopes hand the search back to the pane that asked.
    pub(crate) fn panel_rows(&self, cx: &App) -> Vec<Vec<PanelItem>> {
        let mut rows = vec![Scope::ALL.map(PanelItem::Scope).to_vec()];
        if self.scope() == Scope::Computer {
            let (service, rebuild) = index_control_state(cx);
            let controls: Vec<PanelItem> = [
                service.map(|_| PanelItem::IndexService),
                rebuild.then_some(PanelItem::IndexRebuild),
            ]
            .into_iter()
            .flatten()
            .collect();
            if !controls.is_empty() {
                rows.push(controls);
            }
        }
        let mut filters: Vec<PanelItem> = super::filters::FACETS.map(PanelItem::Filter).to_vec();
        if self.any_filter() {
            filters.push(PanelItem::ClearFilters);
        }
        rows.push(filters);
        rows.push(vec![PanelItem::Contents]);
        rows
    }

    /// Where Tab from the box lands: the selected scope.
    const fn panel_first(&self) -> PanelItem {
        PanelItem::Scope(self.scope())
    }

    /// The keyboard position, moved to a neighbour when its item went away (Clear filters after
    /// clearing, index controls after leaving "this PC").
    pub(crate) fn panel_at(&self, rows: &[Vec<PanelItem>]) -> PanelItem {
        let at = self.panel_cursor;
        if rows.iter().any(|row| row.contains(&at)) {
            return at;
        }
        match at {
            PanelItem::ClearFilters => PanelItem::Filter(Facet::Date),
            _ => PanelItem::Scope(self.scope()),
        }
    }

    /// Moves keyboard focus into the panel at `at`, opening it.
    fn focus_panel(&mut self, at: PanelItem, window: &mut Window, cx: &mut Context<Self>) {
        self.panel_dismissed = false;
        self.scope_strip_open = true;
        self.filter_menu = None;
        self.panel_cursor = at;
        window.focus(&self.panel_focus, cx);
        cx.notify();
    }

    /// Back to the box, the panel staying open.
    fn panel_to_box(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.filter_menu = None;
        self.keep_filter_focus(window, cx);
    }

    fn panel_move(&mut self, mv: Move, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(facet) = self.filter_menu {
            let count = self.menu_choices(facet).len().max(1);
            self.menu_keys = true;
            match mv {
                Move::Up => self.menu_cursor = (self.menu_cursor + count - 1) % count,
                Move::Down => self.menu_cursor = (self.menu_cursor + 1) % count,
                Move::Home => self.menu_cursor = 0,
                Move::End => self.menu_cursor = count - 1,
                // Like a menu bar: the neighbouring filter's menu opens instead.
                Move::Left | Move::Right => {
                    let rows = self.panel_rows(cx);
                    if let Some(PanelItem::Filter(next)) = step(&rows, PanelItem::Filter(facet), mv)
                        && next != facet
                    {
                        self.filter_menu = None;
                        self.toggle_filter_menu(next, true, window, cx);
                    }
                }
                Move::NextRow | Move::PrevRow => {
                    self.filter_menu = None;
                    self.panel_move(mv, window, cx);
                    return;
                }
            }
            cx.notify();
            return;
        }
        // Tab and Shift+Tab are the scope keys: they switch to the next (previous) scope and put
        // the keyboard back in the box, typing on. On the computer search page the folder scopes
        // hand the search back to the pane that asked, so the cycle closes.
        if matches!(mv, Move::NextRow | Move::PrevRow) {
            let next = self.scope().cycle(mv == Move::NextRow);
            self.panel_cursor = PanelItem::Scope(next);
            if !self.request_scope(next, cx) {
                self.panel_to_box(window, cx);
            }
            return;
        }
        let rows = self.panel_rows(cx);
        let at = self.panel_at(&rows);
        let Some(next) = step(&rows, at, mv) else {
            self.panel_to_box(window, cx);
            return;
        };
        match (next, mv) {
            // Scopes are radio buttons: Left, Right, Home and End select.
            (PanelItem::Scope(scope), Move::Left | Move::Right | Move::Home | Move::End) => {
                self.panel_cursor = next;
                if self.request_scope(scope, cx) {
                    return;
                }
            }
            // Coming into the scope row from another row: the selected one.
            (PanelItem::Scope(_), _) => self.panel_cursor = PanelItem::Scope(self.scope()),
            _ => self.panel_cursor = next,
        }
        cx.notify();
    }

    fn panel_activate(&mut self, _: &PanelActivate, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(facet) = self.filter_menu {
            let ix = self.menu_cursor;
            self.pick_menu_choice(facet, ix, window, cx);
            return;
        }
        let rows = self.panel_rows(cx);
        match self.panel_at(&rows) {
            PanelItem::Scope(scope) => {
                if self.request_scope(scope, cx) {
                    return;
                }
            }
            PanelItem::Filter(facet) => self.toggle_filter_menu(facet, true, window, cx),
            PanelItem::ClearFilters => {
                self.clear_filters(window, cx);
                self.panel_cursor = PanelItem::Filter(Facet::Type);
            }
            PanelItem::Contents => {
                if self.contents_usable() {
                    self.toggle_contents(window, cx);
                }
            }
            PanelItem::IndexService => {
                let (service, _) = index_control_state(cx);
                if let (Some(global), Some((installed, false))) =
                    (GlobalSearch::global(cx), service)
                {
                    global.update(cx, |g, cx| g.set_service(!installed, cx));
                }
            }
            PanelItem::IndexRebuild => {
                if let Some(global) = GlobalSearch::global(cx) {
                    global.read(cx).rebuild();
                }
            }
        }
        cx.notify();
    }

    /// Esc: closes the open menu, else the panel (back to the box, which keeps its text).
    fn panel_close(&mut self, _: &PanelClose, window: &mut Window, cx: &mut Context<Self>) {
        if self.filter_menu.take().is_some() {
            cx.notify();
            return;
        }
        self.panel_dismissed = true;
        self.scope_strip_open = false;
        self.keep_filter_focus(window, cx);
    }

    /// Delete on a filter removes it.
    fn panel_clear(&mut self, _: &PanelClear, window: &mut Window, cx: &mut Context<Self>) {
        if self.filter_menu.is_none()
            && let PanelItem::Filter(facet) = self.panel_cursor
        {
            self.set_facet(facet, None, window, cx);
        }
    }

    /// A character typed while the panel has focus goes on into the box.
    fn panel_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let keys = &event.keystroke;
        if keys.modifiers.control || keys.modifiers.alt || keys.modifiers.platform {
            return;
        }
        let Some(text) = keys.key_char.as_deref().filter(|c| !c.trim().is_empty()) else {
            return;
        };
        let query = format!("{}{text}", self.query);
        let end = query.len();
        self.filter_input.update(cx, |input, cx| {
            input.replace_text(query.clone(), cx);
            input.select_range(end..end, cx);
        });
        self.query = query;
        self.filter_menu = None;
        self.scope_strip_open = false;
        self.on_query_changed(cx);
        self.keep_filter_focus(window, cx);
        cx.stop_propagation();
    }

    fn bind_panel_actions<E: InteractiveElement>(el: E, cx: &mut Context<Self>) -> E {
        let mover = |mv: Move| {
            move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                this.panel_move(mv, window, cx);
            }
        };
        let (up, down, left, right) = (
            mover(Move::Up),
            mover(Move::Down),
            mover(Move::Left),
            mover(Move::Right),
        );
        let (home, end, next, prev) = (
            mover(Move::Home),
            mover(Move::End),
            mover(Move::NextRow),
            mover(Move::PrevRow),
        );
        el.on_action(cx.listener(move |this, _: &PanelUp, w, cx| up(this, w, cx)))
            .on_action(cx.listener(move |this, _: &PanelDown, w, cx| down(this, w, cx)))
            .on_action(cx.listener(move |this, _: &PanelLeft, w, cx| left(this, w, cx)))
            .on_action(cx.listener(move |this, _: &PanelRight, w, cx| right(this, w, cx)))
            .on_action(cx.listener(move |this, _: &PanelHome, w, cx| home(this, w, cx)))
            .on_action(cx.listener(move |this, _: &PanelEnd, w, cx| end(this, w, cx)))
            .on_action(cx.listener(move |this, _: &PanelNext, w, cx| next(this, w, cx)))
            .on_action(cx.listener(move |this, _: &PanelPrev, w, cx| prev(this, w, cx)))
            .on_action(cx.listener(Self::panel_activate))
            .on_action(cx.listener(Self::panel_close))
            .on_action(cx.listener(Self::panel_clear))
            .on_key_down(cx.listener(Self::panel_key_down))
    }

    /// Query "this PC" in the background and swap in results when they arrive (dropped if the text
    /// or scope changed meanwhile). Old results stay until then to avoid flicker.
    pub(crate) fn run_global(&mut self, cx: &mut Context<Self>) {
        self.watch_global(cx);
        self.global_serial += 1;
        let serial = self.global_serial;
        // 插件搜索提供者：独立于 Everything/内置索引，按前缀或混合模式异步查询（500 ms 超时）。
        self.run_plugin_search(cx);
        // The index has names only: `content:` is left out (the result area says so).
        let query = iq::without_content(&self.query).trim().to_string();
        let search = GlobalSearch::global(cx).and_then(|g| {
            let g = g.read(cx);
            self.global_count = g.total_count();
            // Everything answers with no index of Arke's own: its state is what the observer
            // watches instead (see `watch_global`).
            self.global_everything_revision = g.everything_revision();
            if query.is_empty() || !g.enabled() {
                None
            } else {
                // Similar names (#396) only once asked for, or when none match as typed.
                g.search(query.clone(), MAX_COMPUTER_HITS, self.similar_opened(), cx)
            }
        });
        let Some(search) = search else {
            self.global_task = None;
            self.search_results = None;
            self.search_cursor = None;
            self.reset_search_pick();
            cx.notify();
            return;
        };
        self.global_task = Some(cx.spawn(async move |this, cx| {
            let found = search.await;
            let _ = this.update(cx, |this, cx| {
                if this.global_serial != serial || this.scope() != Scope::Computer {
                    return;
                }
                let results = this.without_gone(to_results(found, this.search.current_gen()));
                let results = this.arrange_results(results);
                this.show_search_results(results);
                cx.notify();
            });
        }));
    }

    /// 取消上一次插件搜索并派发新的查询；新按键立即中断旧 WASM 调用，过期结果按串行号丢弃。
    pub(crate) fn run_plugin_search(&mut self, cx: &mut Context<Self>) {
        self.plugin_search_serial += 1;
        let serial = self.plugin_search_serial;
        if let Some(cancel) = self.plugin_search_cancel.take() {
            cancel.store(true, Ordering::SeqCst);
        }
        let text = self.query.trim().to_owned();
        let enabled = crate::settings::SettingsStore::global(cx)
            .read(cx)
            .settings
            .plugin_search_enabled;
        let service = if text.is_empty() || !enabled {
            None
        } else {
            crate::plugins::PluginService::global(cx)
        };
        let Some(service) = service else {
            self.plugin_search_task = None;
            self.plugin_search_hits.clear();
            self.plugin_search_prefix = false;
            cx.notify();
            return;
        };
        let cancel = Arc::new(AtomicBool::new(false));
        self.plugin_search_cancel = Some(Arc::clone(&cancel));
        self.plugin_search_task = Some(cx.spawn(async move |this, cx| {
            let worker = service.clone();
            let outcome = cx
                .background_executor()
                .spawn(async move { crate::plugin_search::query_plugins(&worker, &text, &cancel) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.plugin_search_serial != serial || this.scope() != Scope::Computer {
                    return;
                }
                this.plugin_search_hits = outcome.hits;
                this.plugin_search_prefix = outcome.prefix_triggered;
                cx.notify();
            });
        }));
    }

    /// 执行插件搜索命中项：`path` 定位/打开本地路径，`action` 带上下文调用插件命令并弹出提示。
    pub(crate) fn run_plugin_search_hit(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(hit) = self.plugin_search_hits.get(ix).cloned() else {
            return;
        };
        match hit.action {
            crate::plugin_search::PluginHitAction::Path(path) => {
                // 在独立后台线程 stat 目标路径（FakeFs 等实现禁止在 UI 线程调用），
                // 再回 UI 线程：目录直接进入，文件选中打开。
                let fs = Arc::clone(&self.services.fs);
                let (tx, rx) = flume::bounded(1);
                crate::explorer::spawn_thread("plugin-hit-stat", move || {
                    let is_dir = fs
                        .stat(&path)
                        .is_ok_and(|entry| entry.is_dir_like());
                    let (dir, select) = if is_dir {
                        (path.clone(), None)
                    } else {
                        let dir = path
                            .parent()
                            .map_or_else(|| path.clone(), Path::to_path_buf);
                        let name = path
                            .file_name()
                            .map(|n| Arc::<str>::from(n.to_string_lossy().into_owned()));
                        (dir, name)
                    };
                    let _ = tx.send((dir, select));
                });
                cx.spawn_in(window, async move |this, cx| {
                    if let Ok((dir, select)) = rx.recv_async().await {
                        let _ = this.update_in(cx, |this, _window, cx| {
                            this.navigate_selecting(dir, arke_core::NavKind::New, select, cx);
                        });
                    }
                })
                .detach();
            }
            crate::plugin_search::PluginHitAction::Action {
                plugin_id,
                action_id,
                payload: _,
            } => {
                let Some(service) = crate::plugins::PluginService::global(cx) else {
                    return;
                };
                let dir = self
                    .current_path()
                    .map_or_else(String::new, |p| p.display().to_string());
                let selected: Vec<String> = self
                    .selection
                    .names()
                    .map(|n| {
                        self.current_path().map_or_else(
                            || n.to_string(),
                            |p| p.join(n.as_ref()).display().to_string(),
                        )
                    })
                    .collect();
                let (log_plugin, log_action) = (plugin_id.clone(), action_id.clone());
                cx.spawn_in(window, async move |this, cx| {
                    let worker = service.clone();
                    let result = cx
                        .background_executor()
                        .spawn(async move {
                            let cancel = Arc::new(AtomicBool::new(false));
                            worker.run_search_command_blocking(
                                &plugin_id,
                                &action_id,
                                &dir,
                                &selected,
                                "search",
                                Duration::from_secs(1),
                                &cancel,
                            )
                        })
                        .await;
                    let _ = this.update_in(cx, |this, _window, cx| {
                        let text = match result {
                            Ok(message) if !message.is_empty() => message,
                            Ok(_) => t!("search.plugin_action_done").into_owned(),
                            Err(err) => {
                                log::warn!(
                                    "plugin search action {log_plugin}/{log_action} failed: {err}"
                                );
                                t!("search.plugin_action_done").into_owned()
                            }
                        };
                        this.show_notice(text, cx);
                    });
                })
                .detach();
            }
        }
    }

    /// Subscribe to index status on first use of "this PC": requery when built or refreshed,
    /// redraw on other changes (build progress).
    ///
    /// Everything is watched by its state instead of the item count: it has no index of Arke's
    /// own, so nothing is being built and finished — but `Starting` -> `LoadingDb` -> `Ready`
    /// each bring the answer the pending query waits for, and re-running the query then lists it.
    fn watch_global(&mut self, cx: &mut Context<Self>) {
        if self.global_watch.is_some() {
            return;
        }
        let Some(global) = GlobalSearch::global(cx) else {
            return;
        };
        self.global_watch = Some(cx.observe(&global, |this: &mut Self, global, cx| {
            if this.scope() != Scope::Computer {
                return;
            }
            let (count, revision) = {
                let g = global.read(cx);
                (g.total_count(), g.everything_revision())
            };
            if count != this.global_count || revision != this.global_everything_revision {
                this.run_global(cx);
            }
            cx.notify();
        }));
    }

    fn computer_enabled(cx: &App) -> bool {
        GlobalSearch::global(cx).is_some_and(|g| g.read(cx).enabled())
    }

    /// Left side of the context bar (this PC): match count and index status.
    pub(super) fn computer_info(&self, cx: &App) -> Vec<String> {
        let mut parts = Vec::new();
        if let Some(r) = &self.search_results {
            // The index returns only the top matches, so the total is unknown. Exact and similar
            // matches are capped apart.
            let exact = r.hits.len() - r.similar;
            parts.push(
                if exact >= MAX_COMPUTER_HITS || r.similar >= MAX_COMPUTER_HITS {
                    t!("scope.top_hits", count = format_count(MAX_COMPUTER_HITS)).into_owned()
                } else {
                    tn!("info.matched", r.hits.len()).into_owned()
                },
            );
        }
        if let Some(status) = index_status_text(cx) {
            parts.push(status);
        }
        if self
            .search_results
            .as_ref()
            .is_some_and(|r| !r.hits.is_empty())
            && index_incomplete(cx)
        {
            parts.push(t!("scope.results_incomplete").into_owned());
        }
        parts
    }

    /// Whether "this PC" shows the "still indexing" state instead of results: the answer is
    /// incomplete ([`index_incomplete`]: an index being built, or Everything starting) and nothing
    /// has been found yet (a search that finished empty would otherwise read as "no matches").
    pub(crate) fn shows_building_state(&self, cx: &App) -> bool {
        index_incomplete(cx)
            && self
                .search_results
                .as_ref()
                .is_none_or(|r| r.hits.is_empty() && !r.searching)
    }

    /// Placeholder for "this PC" when there's nothing to list yet (off, no text, still indexing);
    /// `None` once there are results.
    pub(super) fn computer_placeholder(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        match self.computer_notice(cx)? {
            ComputerNotice::Off => Some(Self::computer_off_state(cx)),
            ComputerNotice::Contents => Some(self.no_match_state(
                t!("scope.contents_unavailable").into_owned(),
                Some(t!("scope.contents_unavailable_hint").into_owned()),
                cx,
            )),
            ComputerNotice::Prompt => Some(Self::empty_state(
                svg()
                    .path(Icon::Drive.path())
                    .size(theme::s_32())
                    .text_color(theme::text_subtle())
                    .into_any_element(),
                t!("scope.computer_prompt").into_owned(),
                Some(t!("search.syntax").into_owned()),
            )),
            // Everything says what it is doing ("starting", "loading its index") in the status
            // text, the same place the built-in index's build progress shows.
            ComputerNotice::Building => Some(Self::empty_state(
                svg()
                    .path(Icon::Drive.path())
                    .size(theme::s_32())
                    .text_color(theme::text_subtle())
                    .into_any_element(),
                index_status_text(cx).unwrap_or_default(),
                Some(t!("scope.building_hint").into_owned()),
            )),
        }
    }

    /// Which placeholder "this PC" shows with nothing to list yet: off, `content:` (not searched
    /// here), no text typed, or the answer still coming.
    fn computer_notice(&self, cx: &App) -> Option<ComputerNotice> {
        if !Self::computer_enabled(cx) {
            return Some(ComputerNotice::Off);
        }
        if iq::has_content_term(&self.query) {
            return Some(ComputerNotice::Contents);
        }
        if self.query.trim().is_empty() {
            return Some(ComputerNotice::Prompt);
        }
        self.shows_building_state(cx)
            .then_some(ComputerNotice::Building)
    }

    fn computer_off_state(cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex_1()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(theme::s_8())
            .child(
                svg()
                    .path(Icon::Drive.path())
                    .size(theme::s_32())
                    .text_color(theme::text_subtle())
                    .opacity(0.7),
            )
            .child(
                div()
                    .text_size(theme::fs_15())
                    .text_color(theme::text_muted())
                    .child(t!("scope.computer_off").to_string()),
            )
            .child(
                div()
                    .max_w(crate::theme::scaled_px(420.))
                    .text_center()
                    .text_size(theme::fs_12())
                    .text_color(theme::text_subtle())
                    .child(t!("search.index_enable_tip").to_string()),
            )
            .child(
                div()
                    .id("scope-enable-index")
                    .a11y_button(t!("scope.enable"))
                    .mt(theme::s_8())
                    .h(theme::h_ctl())
                    .px(theme::s_16())
                    .flex()
                    .items_center()
                    .rounded(theme::r_8())
                    .cursor_pointer()
                    .bg(theme::signal())
                    .text_color(theme::on_signal())
                    .hover(|s| s.opacity(0.9))
                    .child(t!("scope.enable").to_string())
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        GlobalSearch::enable(cx);
                        this.run_global(cx);
                    })),
            )
            .into_any_element()
    }

    /// No match in this folder: offer buttons to widen the scope directly.
    pub(crate) fn widen_buttons(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        // The computer search page already searches every drive: nothing to widen to.
        if self.computer_page {
            return None;
        }
        let targets: &[(Scope, &'static str, Cow<'static, str>)] = match self.scope() {
            Scope::Here => &[
                (
                    Scope::Subfolders,
                    "widen-subfolders",
                    t!("scope.widen_subfolders"),
                ),
                (
                    Scope::Computer,
                    "widen-computer",
                    t!("scope.widen_computer"),
                ),
            ],
            Scope::Subfolders => &[(
                Scope::Computer,
                "widen-computer",
                t!("scope.widen_computer"),
            )],
            // Content search needs the files themselves: offer the scopes that read them.
            Scope::Computer if iq::has_content_term(&self.query) => &[
                (
                    Scope::Subfolders,
                    "narrow-subfolders",
                    t!("scope.widen_subfolders"),
                ),
                (Scope::Here, "narrow-here", t!("scope.search_here")),
            ],
            Scope::Computer => return None,
        };
        let mut row = div().mt(theme::s_8()).flex().gap(theme::s_8());
        for (target, id, label) in targets {
            let target = *target;
            row = row.child(
                div()
                    .id(*id)
                    .a11y_lazy(gpui::Role::Button, || label.to_string())
                    .h(theme::h_ctl())
                    .px(theme::s_12())
                    .flex()
                    .items_center()
                    .gap(theme::s_6())
                    .rounded(theme::r_8())
                    .border_1()
                    .border_color(theme::line_strong())
                    .cursor_pointer()
                    .text_size(theme::fs_14())
                    .text_color(theme::text())
                    .hover(|s| s.bg(theme::wash_strong()))
                    .child(
                        svg()
                            .path(target.icon().path())
                            .size(theme::icon_sm())
                            .text_color(theme::text_muted()),
                    )
                    .child(label.to_string())
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        if this.request_scope(target, cx) {
                            return;
                        }
                        this.keep_filter_focus(window, cx);
                    })),
            );
        }
        Some(row.into_any_element())
    }

    /// Small chip on the right of the box: shows the scope when it isn't "this folder", even
    /// without focus. Also shown while typing with the strip collapsed; click to reopen the strip.
    /// The scope chip's text: the folder searched (this pane's, or the one searched with its
    /// subfolders), or "This PC".
    pub(super) fn scope_chip_label(&self) -> String {
        let scope = self.scope();
        let folder = match scope {
            Scope::Here => self.folder_label(),
            Scope::Subfolders => self.search_in_name(),
            Scope::Computer => None,
        };
        folder.unwrap_or_else(|| scope.label().to_string())
    }

    /// The name of the folder this pane shows (a drive's full path).
    pub(super) fn folder_label(&self) -> Option<String> {
        self.display_path().map(|p| {
            p.file_name().map_or_else(
                || p.display().to_string(),
                |n| n.to_string_lossy().into_owned(),
            )
        })
    }

    /// The search box's placeholder for the scope in use, always starting with the same verb:
    /// "Search <folder> (Ctrl+F)", "Search subfolders of <folder>", "Search this PC". `short`
    /// drops the folder's name, for a box too narrow for it.
    pub(crate) fn filter_placeholder(&self, locale: &str, short: bool) -> String {
        let name = if short {
            None
        } else if self.scope() == Scope::Subfolders {
            self.search_in_name().or_else(|| self.folder_label())
        } else {
            self.folder_label()
        };
        match (self.scope(), name) {
            (Scope::Here, None) => t!("filter.placeholder", locale = locale),
            (Scope::Here, Some(folder)) => {
                t!("filter.placeholder_in", folder = folder, locale = locale)
            }
            (Scope::Subfolders, None) => t!("filter.search_placeholder", locale = locale),
            (Scope::Subfolders, Some(name)) => {
                t!("filter.search_in_placeholder", name = name, locale = locale)
            }
            (Scope::Computer, _) => t!("filter.computer_placeholder", locale = locale),
        }
        .into_owned()
    }

    pub(super) fn render_scope_chip(
        &self,
        focused: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let scope = self.scope();
        let here = scope == Scope::Here;
        if here && (!focused || self.query.is_empty()) {
            return None;
        }
        Some(
            div()
                .id("scope-chip")
                .a11y_button(t!("scope.chip_tip"))
                .aria_description(scope.label().to_string())
                .h(theme::s_20())
                .px(theme::s_6())
                .flex()
                .flex_none()
                .items_center()
                .gap(theme::s_4())
                .rounded(theme::r_4())
                .cursor_pointer()
                .when(here, |d| {
                    d.text_color(theme::text_muted())
                        .hover(|s| s.bg(theme::wash_strong()))
                })
                .when(!here, |d| {
                    d.bg(theme::signal_wash())
                        .text_color(theme::text())
                        .hover(|s| s.bg(theme::wash_strong()))
                })
                .text_size(theme::fs_12())
                .child(
                    svg()
                        .path(scope.icon().path())
                        .size(theme::icon_sm())
                        .text_color(if here {
                            theme::text_subtle()
                        } else {
                            theme::signal()
                        }),
                )
                .child(self.scope_chip_label())
                // No tooltip while the strip it opens is showing: it would cover the strip.
                .when(
                    !(focused && (self.query.is_empty() || self.scope_strip_open)),
                    |d| d.tooltip_below(t!("scope.chip_tip")),
                )
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    // Don't let the box's click select all text again.
                    cx.stop_propagation();
                    this.scope_strip_open = !this.scope_strip_open;
                    this.panel_dismissed = false;
                    this.keep_filter_focus(window, cx);
                }))
                .into_any_element(),
        )
    }

    /// One segment of the scope row; `at`: the keyboard is on it.
    fn scope_segment(scope: Scope, on: bool, at: bool, cx: &mut Context<Self>) -> AnyElement {
        div()
            .id(match scope {
                Scope::Here => "scope-here",
                Scope::Subfolders => "scope-subfolders",
                Scope::Computer => "scope-computer",
            })
            .a11y_lazy(gpui::Role::RadioButton, || scope.label().to_string())
            .aria_toggled(crate::a11y::toggled(on))
            .when(at, gpui::StatefulInteractiveElement::aria_active_descendant)
            .flex_1()
            .min_w_0()
            .h(theme::h_ctl_md())
            .px(theme::s_8())
            .flex()
            .items_center()
            .justify_center()
            .gap(theme::s_6())
            .rounded(theme::r_4())
            .border_1()
            .border_color(if at {
                theme::signal_line()
            } else {
                theme::clear()
            })
            .cursor_pointer()
            .text_size(theme::fs_12())
            .whitespace_nowrap()
            // Same segmented style as the view switcher: raised pill on a recessed track.
            .when(on, |d| {
                d.bg(theme::segment_thumb())
                    .shadow(theme::elev_thumb())
                    .text_color(theme::text())
                    .font_weight(theme::FW_STRONG)
            })
            .when(!on, |d| {
                d.text_color(theme::text_muted())
                    .hover(|s| s.bg(theme::wash()).text_color(theme::text()))
            })
            .child(
                svg()
                    .path(scope.icon().path())
                    .flex_none()
                    .size(theme::icon_sm())
                    .text_color(if on {
                        theme::signal()
                    } else {
                        theme::text_muted()
                    }),
            )
            .child(div().min_w_0().truncate().child(scope.label().to_string()))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                if this.request_scope(scope, cx) {
                    return;
                }
                this.panel_cursor = PanelItem::Scope(scope);
                if !this.panel_focus.is_focused(window) {
                    this.keep_filter_focus(window, cx);
                }
            }))
            .into_any_element()
    }

    /// The search panel below the focused box (floats over the content): where to search, what
    /// that scope does (index status for "this PC"), the filters, and a keyboard hint.
    pub(super) fn render_scope_strip(
        &self,
        box_width: Pixels,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let current = self.scope();
        let keyboard = self.panel_focus.is_focused(window);
        let rows = self.panel_rows(cx);
        // The keyboard position, while the panel has focus and no menu is open.
        let cursor = (keyboard && self.filter_menu.is_none()).then(|| self.panel_at(&rows));
        let segments = Scope::ALL.map(|scope| {
            Self::scope_segment(
                scope,
                scope == current,
                cursor == Some(PanelItem::Scope(scope)),
                cx,
            )
        });
        // Drawn on the computer search page too: its folder scopes hand the search back to the
        // pane that asked, so the row shows where the cycle goes.
        let scope_row = div()
            .flex()
            .flex_col()
            .gap(theme::s_8())
            .child(panel_heading(t!("scope.section"), None))
            .child(
                div()
                    .id("scope-group")
                    .a11y(gpui::Role::RadioGroup, t!("scope.section"))
                    .p(theme::s_2())
                    .flex()
                    .gap(theme::s_2())
                    .rounded(theme::r_8())
                    .bg(theme::segment_track())
                    .children(segments),
            );
        let status = div()
            .min_h(theme::s_24())
            .flex()
            .items_center()
            .gap(theme::s_8())
            .text_size(theme::fs_12())
            .text_color(theme::text_subtle())
            .child(div().flex_1().min_w_0().child(match current {
                Scope::Here => t!("scope.here_hint").to_string(),
                Scope::Subfolders => self.search_in_name().map_or_else(
                    || t!("scope.subfolders_hint").to_string(),
                    |name| t!("scope.search_in_hint", name = name).to_string(),
                ),
                Scope::Computer => {
                    index_status_text(cx).unwrap_or_else(|| t!("scope.computer_off").into_owned())
                }
            }))
            .when(current == Scope::Computer, |d| {
                d.children(index_controls(cursor, cx))
            });
        let footer = div()
            .flex()
            .justify_end()
            .text_size(theme::fs_12())
            .text_color(theme::text_subtle())
            .child(if keyboard {
                t!("scope.keys_hint").into_owned()
            } else {
                t!("scope.tab_hint").into_owned()
            });
        let panel = div()
            .id("search-panel")
            .key_context(PANEL_CONTEXT)
            .track_focus(&self.panel_focus)
            .a11y(gpui::Role::Group, t!("search.panel"))
            .relative()
            // At least as wide as the box above it, so the two line up.
            .w(panel_width(box_width))
            .p(theme::s_16())
            .flex()
            .flex_col()
            // Sections apart, their parts close: everything on one left edge.
            .gap(theme::s_16())
            // No border: GPUI draws it over the children, through an open filter menu.
            .rounded(theme::r_8())
            .bg(theme::overlay())
            .shadow(theme::elev_3())
            .ui_font()
            .occlude()
            // Clicks on the panel must not start a marquee in the list below or move focus.
            .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
            })
            .child(super::filters::panel_measure(&self.panel_geometry))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(theme::s_8())
                    .child(scope_row)
                    .child(status),
            )
            .child(self.render_filter_section(cursor, cx))
            .child(footer)
            // Last, so it covers what is below its button.
            .children(self.render_filter_menu(keyboard, cx));
        let panel = Self::bind_panel_actions(panel, cx);
        float_under_box(
            box_width,
            crate::motion::appear(panel, "search-panel-appear", 0., -crate::motion::NUDGE),
        )
    }
}

/// Width of the search panel under a box `box_width` wide: its own width, or the box's when
/// that is wider.
pub(super) fn panel_width(box_width: Pixels) -> Pixels {
    box_width.max(theme::search_panel_w())
}

/// The search panel's place: under the box `box_width` wide, centered on it (lined up with it
/// when the box is as wide), kept inside the window.
fn float_under_box(box_width: Pixels, panel: AnyElement) -> AnyElement {
    div()
        .absolute()
        .top(theme::h_ctl() + theme::s_4())
        .left((box_width - panel_width(box_width)) / 2.)
        .child(
            deferred(
                anchored()
                    .anchor(gpui::Anchor::TopLeft)
                    .snap_to_window_with_margin(theme::s_8())
                    .child(panel),
            )
            .with_priority(2),
        )
        .into_any_element()
}

#[cfg(test)]
impl Explorer {
    /// The folder the subfolder search walks (`None` before the first walk), and whether the
    /// search box has focus.
    pub(crate) fn search_walk_for_test(
        &self,
        window: &Window,
        cx: &App,
    ) -> (Option<PathBuf>, bool) {
        let focused = self
            .filter_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        (
            self.search_root.as_ref().map(|(root, _)| root.clone()),
            focused,
        )
    }

    /// Whether the panel has focus, the keyboard position, and the open menu with its cursor.
    pub(crate) fn panel_state_for_test(
        &self,
        window: &Window,
    ) -> (bool, PanelItem, Option<(Facet, usize)>) {
        (
            self.panel_focus.is_focused(window),
            self.panel_cursor,
            self.filter_menu.map(|f| (f, self.menu_cursor)),
        )
    }

    /// Whether the open filter menu's keyboard row is lit.
    pub(crate) const fn filter_menu_keys_for_test(&self) -> bool {
        self.menu_keys
    }

    pub(crate) const fn panel_dismissed_for_test(&self) -> bool {
        self.panel_dismissed
    }

    /// Which placeholder "this PC" shows instead of the list (`None` when it lists results).
    pub(crate) fn computer_notice_for_test(&self, cx: &App) -> Option<ComputerNotice> {
        self.computer_notice(cx)
    }

    /// How many controls "this PC" offers in the panel (background service, rebuild). Everything
    /// answering leaves none.
    pub(crate) fn index_controls_for_test(cx: &mut Context<Self>) -> usize {
        index_controls(None, cx).len()
    }

    /// The whole-PC query's serial: a cleared or replaced query bumps it, so an answer still on
    /// its way is dropped.
    pub(crate) const fn global_serial_for_test(&self) -> u64 {
        self.global_serial
    }
}

/// The whole-PC index is being built with no finished one to answer from (first run, or after
/// an update changed its format): searches only see what the walk has found so far.
///
/// Everything has no index of Arke's own: its item count stays unknown forever, and a query waits
/// only while it starts or loads its database. Once it is `Ready` an empty result really is "no
/// matches", and the context bar must not claim otherwise (AC5).
fn index_incomplete(cx: &App) -> bool {
    GlobalSearch::global(cx).is_some_and(|g| {
        let g = g.read(cx);
        if !g.enabled() {
            return false;
        }
        if g.using_everything() {
            return matches!(
                g.everything_state(),
                EverythingState::Starting | EverythingState::LoadingDb
            );
        }
        g.status.count.is_none()
    })
}

/// Index status ("this PC N items · live updates…"); `None` when off.
fn index_status_text(cx: &App) -> Option<String> {
    let global = GlobalSearch::global(cx)?;
    let global = global.read(cx);
    if !global.enabled() {
        return None;
    }
    let status = global.status;
    let mut text = if global.using_everything() {
        // Everything indexes the drives itself: say what it is doing instead of an item count.
        match global.everything_state() {
            EverythingState::InstalledOffline => t!("search.everything_standby"),
            EverythingState::Starting => t!("search.everything_starting"),
            EverythingState::LoadingDb => t!("search.everything_loading"),
            // Ready: the other states never use Everything.
            _ => t!("search.everything_ready"),
        }
        .into_owned()
    } else {
        let text = match (status.count, status.scanning) {
            (None, scanned) => t!(
                "search.index_building",
                count = format_count(scanned.unwrap_or(0))
            ),
            (Some(n), Some(_)) => t!("search.index_updating", count = format_count(n)),
            (Some(n), None) if status.live => t!("search.index_live", count = format_count(n)),
            (Some(n), None) => t!("search.index_ready", count = format_count(n)),
        };
        let mut text = text.into_owned();
        if status.waiting {
            text.push_str(&t!("search.index_waiting"));
        }
        text
    };
    // Network locations: total count; unreachable ones are named (results are from last time).
    let count: usize = global.net.iter().filter_map(|n| n.status.count).sum();
    // No network results yet (none added or never opened): don't write "0 network items".
    if count > 0 {
        text.push_str(" · ");
        text.push_str(&tn!("search.index_network_total", count));
        let offline = global.net.iter().filter(|n| n.offline).count();
        if offline > 0 {
            text.push_str(&t!("search.index_network_offline", count = offline));
        }
    }
    Some(text)
}

/// "This PC" index controls: the background service (`Some((installed, busy))` once known) and
/// whether a rebuild can be started (only once built: changes made while off need it).
///
/// Everything answers from its own index, so Arke has no service to connect and nothing to
/// rebuild there (R4: no `arke-indexd` bolt, no rebuild button).
fn index_control_state(cx: &App) -> (Option<(bool, bool)>, bool) {
    let Some(global) = GlobalSearch::global(cx) else {
        return (None, false);
    };
    let g = global.read(cx);
    if !g.enabled() || g.using_everything() {
        return (None, false);
    }
    let status = g.status;
    (
        g.service_installed
            .map(|installed| (installed, g.service_busy)),
        status.scanning.is_none() && status.count.is_some(),
    )
}

/// Controls for "this PC" in the panel: live updates (background service), rebuild index.
fn index_controls(cursor: Option<PanelItem>, cx: &mut Context<Explorer>) -> Vec<AnyElement> {
    let Some(global) = GlobalSearch::global(cx) else {
        return Vec::new();
    };
    let (service, rebuild) = index_control_state(cx);
    let status = global.read(cx).status;
    let mut out = Vec::new();
    if let Some((installed, busy)) = service {
        let tip = if busy {
            t!("search.service_busy")
        } else if !installed {
            t!("search.service_install")
        } else if status.live {
            t!("search.service_live")
        } else if status.scanning.is_some() || status.count.is_none() {
            // Rebuilding and not yet following the journal; not a disconnect.
            t!("search.service_building")
        } else {
            t!("search.service_offline")
        };
        let color = if installed && status.live {
            theme::signal()
        } else {
            theme::text_muted()
        };
        let global = global.clone();
        out.push(
            icon_button(
                "scope-index-service",
                Icon::Bolt,
                color,
                tip,
                busy,
                cursor == Some(PanelItem::IndexService),
            )
            .on_click(move |_: &ClickEvent, _, cx| {
                if !busy {
                    global.update(cx, |g, cx| g.set_service(!installed, cx));
                }
            })
            .into_any_element(),
        );
    }
    if rebuild {
        let tip = if status.live {
            t!("search.index_rebuild_live")
        } else {
            t!("search.index_rebuild")
        };
        out.push(
            icon_button(
                "scope-index-rebuild",
                Icon::Refresh,
                theme::text_muted(),
                tip,
                false,
                cursor == Some(PanelItem::IndexRebuild),
            )
            .on_click(move |_: &ClickEvent, _, cx| global.read(cx).rebuild())
            .into_any_element(),
        );
    }
    out
}

fn icon_button(
    id: &'static str,
    icon: Icon,
    color: gpui::Rgba,
    tip: Cow<'static, str>,
    busy: bool,
    at: bool,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .a11y_button(tip.clone())
        .a11y_disabled(busy)
        .when(at, gpui::StatefulInteractiveElement::aria_active_descendant)
        .flex_none()
        .size(theme::s_24())
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme::r_4())
        .border_1()
        .border_color(if at {
            theme::signal_line()
        } else {
            theme::clear()
        })
        .when(!busy, |d| {
            d.cursor_pointer().hover(|s| s.bg(theme::wash_strong()))
        })
        .child(
            svg()
                .path(icon.path())
                .size(theme::icon_sm())
                .text_color(color),
        )
        .tooltip(crate::workspace::tooltip(tip))
}

#[cfg(test)]
mod tests {
    use super::{Move, PanelItem, Scope, step};
    use arke_core::index_query::Facet;

    #[test]
    fn panel_moves_by_row_and_column_and_leaves_at_the_edges() {
        use PanelItem::{ClearFilters, Contents, Filter};
        let rows = vec![
            Scope::ALL.map(PanelItem::Scope).to_vec(),
            vec![
                Filter(Facet::Type),
                Filter(Facet::Size),
                Filter(Facet::Date),
                ClearFilters,
            ],
            vec![Contents],
        ];
        let here = PanelItem::Scope(Scope::Here);
        let computer = PanelItem::Scope(Scope::Computer);
        assert_eq!(
            step(&rows, here, Move::Right),
            Some(PanelItem::Scope(Scope::Subfolders))
        );
        assert_eq!(
            step(&rows, here, Move::Left),
            Some(here),
            "stops at the start"
        );
        assert_eq!(
            step(&rows, computer, Move::Right),
            Some(computer),
            "stops at the end"
        );
        assert_eq!(step(&rows, here, Move::End), Some(computer));
        // Down keeps the column; a shorter row takes its last item.
        assert_eq!(step(&rows, computer, Move::Down), Some(Filter(Facet::Date)));
        assert_eq!(step(&rows, ClearFilters, Move::Down), Some(Contents));
        assert_eq!(step(&rows, Contents, Move::Down), Some(Contents));
        assert_eq!(step(&rows, Contents, Move::Up), Some(Filter(Facet::Type)));
        // Up from the first row, Tab past the last and Shift+Tab before the first: the box.
        assert_eq!(step(&rows, here, Move::Up), None);
        assert_eq!(step(&rows, Contents, Move::NextRow), None);
        assert_eq!(step(&rows, here, Move::PrevRow), None);
        assert_eq!(
            step(&rows, computer, Move::NextRow),
            Some(Filter(Facet::Type))
        );
        assert_eq!(
            step(&rows, Contents, Move::PrevRow),
            Some(Filter(Facet::Type))
        );
        // Gone from the rows (Clear filters after clearing): no move.
        assert_eq!(step(&rows[..1], ClearFilters, Move::Left), None);
    }

    #[test]
    fn the_scopes_cycle_in_drawn_order_both_ways() {
        use Scope::{Computer, Here, Subfolders};
        assert_eq!(Here.cycle(true), Subfolders);
        assert_eq!(Subfolders.cycle(true), Computer);
        assert_eq!(Computer.cycle(true), Here, "Tab wraps");
        assert_eq!(Here.cycle(false), Computer);
        assert_eq!(Subfolders.cycle(false), Here);
        assert_eq!(Computer.cycle(false), Subfolders, "Shift+Tab wraps");
    }
}
