//! The filter section of the search panel (Type, Size, Date modified, Contents) and the content
//! search for "this folder".
//!
//! Each filter is a dropdown button showing its value ("Type: Images"); it opens a menu with a
//! check on the current choice, and a set filter is a token with an × to remove it. The buttons
//! are a view of the box text: picking writes the term (`type:image`, `size:>1mb`, `dm:thisweek`,
//! `content:"…"`) through `arke_core::index_query::set_facet`, and every render reads the state
//! back from the text, so typing a term sets its button and removing the button removes the term.
//!
//! Content search in "this folder" reads the folder's files on a background thread and streams
//! matches into the filtered list; "subfolders" does it in the search service. "This PC" can't
//! (the index has names only), which the Contents switch and the result area say.

use std::borrow::Cow;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use arke_core::Entry;
use arke_core::content::{ContentMatcher, worth_reading};
use arke_core::filter::filter_by_query;
use arke_core::index_query::{
    self as iq, DatePreset, Facet, FacetState, Query, SizePreset, TypeFilter,
};
use gpui::{
    AnimationExt as _, AnyElement, Bounds, ClickEvent, Context, Focusable as _, MouseButton,
    MouseDownEvent, Pixels, Window, canvas, div, prelude::*, px, svg,
};
use rust_i18n::t;

use super::scope::{PanelItem, Scope};
use super::{Explorer, FilterKey, Filtered, spawn_thread};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::theme;

/// Minimum time between list updates while matches stream in.
const STREAM_EVERY: Duration = Duration::from_millis(80);
/// Files of a network folder read at once by a content search: each waits on a round trip to
/// the server, not on a disk here.
const NET_READERS: usize = 8;

/// The dropdown filters, in panel order.
pub(crate) const FACETS: [Facet; 3] = [Facet::Type, Facet::Size, Facet::Date];

/// A running content search over the current folder. Dropping it stops the reader thread.
pub(crate) struct ContentFilter {
    cancel: Arc<AtomicBool>,
    /// Files read so far.
    read: Arc<AtomicUsize>,
    /// Files to read (known once the reader has applied the other filters).
    total: Arc<AtomicUsize>,
}

impl Drop for ContentFilter {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// 插件目录过滤器结果的缓存键：代际、模型版本、排序、查询文本与激活的芯片键。
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct PluginFilterKey {
    generation: arke_core::Gen,
    version: u64,
    sorted_by: arke_core::SortSpec,
    query: String,
    filters: Vec<String>,
}

/// 一次插件目录过滤器求值的结果。
pub(crate) struct PluginFiltered {
    pub(crate) key: PluginFilterKey,
    pub(crate) entries: Arc<Vec<Entry>>,
}

enum Found {
    /// A matching file and its place among the files read.
    Match(usize, Entry),
    Progress,
    Done,
}

/// Where the panel and its filter buttons were drawn last frame, so a filter's menu can open
/// right under its button inside the panel (screen readers then keep it in the panel's tree).
#[derive(Default)]
pub(crate) struct PanelGeometry {
    panel: Option<Bounds<Pixels>>,
    buttons: [Option<Bounds<Pixels>>; 3],
}

/// Which bounds a [`measure`] element records.
#[derive(Clone, Copy)]
enum Measured {
    Panel,
    Button(usize),
}

impl PanelGeometry {
    /// Records `bounds`; true when they moved (redraw so the menu follows).
    fn set(&mut self, what: Measured, bounds: Bounds<Pixels>) -> bool {
        let slot = match what {
            Measured::Panel => &mut self.panel,
            Measured::Button(ix) => &mut self.buttons[ix],
        };
        let moved = *slot != Some(bounds);
        *slot = Some(bounds);
        moved
    }
}

/// Invisible element recording where its parent was drawn.
fn measure(geometry: &Rc<RefCell<PanelGeometry>>, what: Measured) -> impl IntoElement {
    let geometry = Rc::clone(geometry);
    canvas(
        move |bounds, window, _| {
            if geometry.borrow_mut().set(what, bounds) {
                window.refresh();
            }
        },
        |_, (), _, _| {},
    )
    // Pinned to the corner: without insets an absolute child starts inside its parent's padding,
    // which put a filter's menu and the press that closes it off its button.
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// Records the panel's bounds (place it inside the panel).
pub(crate) fn panel_measure(geometry: &Rc<RefCell<PanelGeometry>>) -> impl IntoElement {
    measure(geometry, Measured::Panel)
}

fn type_label(t: TypeFilter) -> Cow<'static, str> {
    match t {
        TypeFilter::Folder => t!("filter.type_folder"),
        TypeFilter::Document => t!("filter.type_document"),
        TypeFilter::Image => t!("filter.type_image"),
        TypeFilter::Audio => t!("filter.type_audio"),
        TypeFilter::Video => t!("filter.type_video"),
        TypeFilter::Archive => t!("filter.type_archive"),
        TypeFilter::Code => t!("filter.type_code"),
        TypeFilter::Executable => t!("filter.type_app"),
    }
}

fn size_label(p: SizePreset) -> Cow<'static, str> {
    match p {
        SizePreset::Over1Mb => t!("filter.size_over", size = "1 MB"),
        SizePreset::Over100Mb => t!("filter.size_over", size = "100 MB"),
        SizePreset::Over1Gb => t!("filter.size_over", size = "1 GB"),
        SizePreset::Empty => t!("filter.size_empty"),
    }
}

fn date_label(p: DatePreset) -> Cow<'static, str> {
    match p {
        DatePreset::Today => t!("filter.date_today"),
        DatePreset::ThisWeek => t!("filter.date_week"),
        DatePreset::ThisMonth => t!("filter.date_month"),
        DatePreset::ThisYear => t!("filter.date_year"),
    }
}

pub(crate) fn facet_name(facet: Facet) -> Cow<'static, str> {
    match facet {
        Facet::Type => t!("filter.type"),
        Facet::Size => t!("filter.size"),
        Facet::Date => t!("filter.date"),
        Facet::Content => t!("filter.contents"),
    }
}

/// The "no filter" row of a menu.
fn any_label(facet: Facet) -> Cow<'static, str> {
    match facet {
        Facet::Size => t!("filter.any_size"),
        Facet::Date => t!("filter.any_date"),
        Facet::Type | Facet::Content => t!("filter.any_type"),
    }
}

const fn facet_id(facet: Facet) -> &'static str {
    match facet {
        Facet::Type => "filter-type",
        Facet::Size => "filter-size",
        Facet::Date => "filter-date",
        Facet::Content => "filter-contents",
    }
}

const fn facet_slot(facet: Facet) -> usize {
    match facet {
        Facet::Type | Facet::Content => 0,
        Facet::Size => 1,
        Facet::Date => 2,
    }
}

/// What a set filter shows: the preset's name, or the terms as typed. `None` when off.
fn state_label<T: Copy>(
    state: &FacetState<T>,
    label: impl Fn(T) -> Cow<'static, str>,
) -> Option<String> {
    match state {
        FacetState::Off => None,
        FacetState::Preset(p) => Some(label(*p).into_owned()),
        FacetState::Custom(raw) => Some(raw.clone()),
    }
}

/// One row of a filter menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MenuChoice {
    pub(crate) label: String,
    /// The term it writes; `None` removes the filter.
    pub(crate) term: Option<String>,
    pub(crate) selected: bool,
}

/// Menu rows for one facet's state: "Any …" first, then terms typed by hand (kept as they are),
/// then the presets.
fn choices<T: Copy + PartialEq>(
    facet: Facet,
    state: &FacetState<T>,
    presets: &[T],
    label: impl Fn(T) -> Cow<'static, str>,
    term: impl Fn(T) -> &'static str,
) -> Vec<MenuChoice> {
    let mut out = vec![MenuChoice {
        label: any_label(facet).into_owned(),
        term: None,
        selected: *state == FacetState::Off,
    }];
    if let FacetState::Custom(raw) = state {
        out.push(MenuChoice {
            label: t!("filter.custom", term = raw).into_owned(),
            term: Some(raw.clone()),
            selected: true,
        });
    }
    out.extend(presets.iter().map(|p| MenuChoice {
        label: label(*p).into_owned(),
        term: Some(term(*p).to_owned()),
        selected: *state == FacetState::Preset(*p),
    }));
    out
}

impl Explorer {
    /// Makes this pane the window's computer search tab ("整機搜尋"): the flag, the text seeded,
    /// then the whole-PC scope entered, so the first query runs once with that text. Focus is left
    /// to the caller ([`Self::focus_search_box`]), which lets a moved split tab restore its side.
    pub(crate) fn init_computer_page(&mut self, text: String, cx: &mut Context<Self>) {
        self.computer_page = true;
        if !text.is_empty() {
            self.filter_input
                .update(cx, |input, cx| input.set_text(text.clone(), cx));
            self.query = text;
        }
        self.set_scope(crate::explorer::scope::Scope::Computer, cx);
    }

    /// A whole-PC search asked for again with the tab already open: a non-empty `text` replaces
    /// the query and searches it, an empty one only takes the cursor into the box.
    pub(crate) fn reuse_computer_search(
        &mut self,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if text.is_empty() {
            self.focus_search_box(window, cx);
            return;
        }
        self.write_query(text, None, true, window, cx);
    }

    /// Back from the whole-PC search page to the folder scope it was asked from
    /// (`ExplorerEvent::LeaveComputerSearch`): the text comes back, the scope starts the search,
    /// and the cursor goes to the box.
    pub(crate) fn resume_folder_search(
        &mut self,
        text: String,
        scope: crate::explorer::scope::Scope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_scope(scope, cx);
        self.write_query(text, None, true, window, cx);
    }

    /// Puts the cursor in the search box with its text selected, ready to type over.
    pub(crate) fn focus_search_box(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_filter_input(window, cx);
    }

    /// Focus stays in the panel when it has it (keyboard use); `focus_box` moves it to the box
    /// with the caret at `caret` (default: the end), for terms that need typing.
    fn write_query(
        &mut self,
        text: String,
        caret: Option<usize>,
        focus_box: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Ctrl+Z in the box takes the filter back out.
        self.filter_input.update(cx, |input, cx| {
            input.replace_text(text.clone(), cx);
            let at = caret.unwrap_or(text.len());
            input.select_range(at..at, cx);
        });
        self.query = text;
        self.scope_strip_open = true;
        self.on_query_changed(cx);
        let focus = self.filter_input.read(cx).focus_handle(cx);
        if focus_box || !self.panel_focus.is_focused(window) {
            window.focus(&focus, cx);
        }
        cx.notify();
    }

    pub(crate) fn set_facet(
        &mut self,
        facet: Facet,
        term: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = iq::set_facet(&self.query, facet, term);
        self.filter_menu = None;
        self.write_query(text, None, false, window, cx);
    }

    pub(crate) fn toggle_contents(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let on = !iq::has_content_term(&self.query);
        let text = iq::set_content_search(&self.query, on);
        // Empty `content:""`: put the caret between the quotes, ready to type.
        let empty = on && text.ends_with("\"\"");
        let caret = empty.then(|| text.len() - 1);
        self.filter_menu = None;
        self.write_query(text, caret, empty, window, cx);
    }

    /// Removes every filter (the name text stays; content text becomes name text again).
    pub(crate) fn clear_filters(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut text = iq::set_content_search(&self.query, false);
        for facet in FACETS {
            text = iq::set_facet(&text, facet, None);
        }
        self.filter_menu = None;
        self.write_query(text, None, false, window, cx);
    }

    /// Why Contents can't be used here: whole-PC search only knows names, and on SFTP or
    /// WebDAV reading every file would download it.
    fn contents_unavailable(&self) -> Option<Cow<'static, str>> {
        if self.scope() == Scope::Computer {
            Some(t!("filter.contents_unavailable"))
        } else if self.on_remote() {
            Some(t!("filter.contents_remote"))
        } else {
            None
        }
    }

    /// Contents can be switched now (it can always be turned off).
    pub(crate) fn contents_usable(&self) -> bool {
        self.contents_unavailable().is_none() || iq::has_content_term(&self.query)
    }

    /// The value a Type, Size or Date filter shows; `None` when off.
    pub(crate) fn facet_value(&self, facet: Facet) -> Option<String> {
        let text = self.query.as_str();
        match facet {
            Facet::Type => state_label(&iq::type_state(text), type_label),
            Facet::Size => state_label(&iq::size_state(text), size_label),
            Facet::Date => state_label(&iq::date_state(text, crate::win::clock()), date_label),
            Facet::Content => iq::has_content_term(text).then(|| facet_name(facet).into_owned()),
        }
    }

    /// Some filter is set (Clear filters shows).
    pub(crate) fn any_filter(&self) -> bool {
        FACETS.iter().any(|f| self.facet_value(*f).is_some()) || iq::has_content_term(&self.query)
    }

    /// Rows of `facet`'s menu for the current text.
    pub(crate) fn menu_choices(&self, facet: Facet) -> Vec<MenuChoice> {
        let text = self.query.as_str();
        match facet {
            Facet::Type => choices(
                facet,
                &iq::type_state(text),
                &TypeFilter::ALL,
                type_label,
                type_term,
            ),
            Facet::Size => choices(
                facet,
                &iq::size_state(text),
                &SizePreset::ALL,
                size_label,
                SizePreset::term,
            ),
            Facet::Date => choices(
                facet,
                &iq::date_state(text, crate::win::clock()),
                &DatePreset::ALL,
                date_label,
                DatePreset::term,
            ),
            Facet::Content => Vec::new(),
        }
    }

    /// Opens `facet`'s menu (or closes it when open) with the cursor on the current choice, shown
    /// when opened with the keys (`keys`). The panel takes keyboard focus so the arrows move in the
    /// menu.
    pub(crate) fn toggle_filter_menu(
        &mut self,
        facet: Facet,
        keys: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.filter_menu == Some(facet) {
            self.filter_menu = None;
        } else {
            self.filter_menu = Some(facet);
            self.menu_keys = keys;
            self.menu_cursor = self
                .menu_choices(facet)
                .iter()
                .position(|c| c.selected)
                .unwrap_or(0);
        }
        self.panel_cursor = PanelItem::Filter(facet);
        self.scope_strip_open = true;
        window.focus(&self.panel_focus, cx);
        cx.notify();
    }

    /// Picks row `ix` of `facet`'s menu and closes it.
    pub(crate) fn pick_menu_choice(
        &mut self,
        facet: Facet,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(choice) = self.menu_choices(facet).into_iter().nth(ix) {
            self.set_facet(facet, choice.term.as_deref(), window, cx);
        }
        self.filter_menu = None;
        cx.notify();
    }

    /// The Filters section of the panel: heading (with Clear filters), the three dropdowns and the
    /// Contents switch. `cursor` is the keyboard position while the panel has focus.
    pub(super) fn render_filter_section(
        &self,
        cursor: Option<PanelItem>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let clear = self.any_filter().then(|| {
            let at = cursor == Some(PanelItem::ClearFilters);
            div()
                .id("filter-clear-all")
                .a11y_button(t!("filter.clear_all"))
                .when(at, gpui::StatefulInteractiveElement::aria_active_descendant)
                .h(theme::s_24())
                .px(theme::s_8())
                .flex()
                .items_center()
                .rounded(theme::r_4())
                .border_1()
                .border_color(if at {
                    theme::signal_line()
                } else {
                    theme::clear()
                })
                .cursor_pointer()
                .text_size(theme::fs_12())
                .text_color(theme::text_muted())
                .hover(|s| s.bg(theme::wash_strong()).text_color(theme::text()))
                .child(t!("filter.clear_all").into_owned())
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.clear_filters(window, cx);
                }))
                .into_any_element()
        });
        let buttons = FACETS.map(|facet| {
            let at = cursor == Some(PanelItem::Filter(facet));
            self.filter_button(facet, at, cx)
        });
        div()
            .flex()
            .flex_col()
            .gap(theme::s_8())
            .child(super::scope::panel_heading(t!("filter.section"), clear))
            .child(
                div()
                    .id("filter-group")
                    .a11y(gpui::Role::Group, t!("filter.section"))
                    .flex()
                    .flex_wrap()
                    .gap(theme::s_8())
                    .children(buttons),
            )
            .child(self.contents_row(cursor == Some(PanelItem::Contents), cx))
            .child(self.plugin_filter_row(cx))
            .into_any_element()
    }

    /// 插件声明的目录过滤器以芯片形式列出；点击切换激活状态（与名称/拼音过滤正交叠加）。
    fn plugin_filter_row(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.plugin_filters.is_empty() {
            return div().into_any_element();
        }
        let chips = self.plugin_filters.iter().map(|filter| {
            let key = filter.stable_id();
            let active = self.active_plugin_filters.contains(&key);
            let label = filter.filter.label.clone();
            let click_key = key.clone();
            let tip = if filter.filter.description.is_empty() {
                format!("{} · {}", filter.plugin_name, label)
            } else {
                filter.filter.description.clone()
            };
            div()
                .id(format!("plugin-filter-{key}"))
                .debug_selector({
                    let selector = format!("plugin-filter-{key}");
                    move || selector
                })
                .a11y(gpui::Role::Button, label.clone())
                .aria_toggled(crate::a11y::toggled(active))
                .flex()
                .items_center()
                .h(theme::s_24())
                .px(theme::s_8())
                .rounded(theme::r_4())
                .border_1()
                .border_color(if active {
                    theme::signal_line()
                } else {
                    theme::line()
                })
                .bg(if active {
                    theme::signal_wash()
                } else {
                    theme::clear()
                })
                .cursor_pointer()
                .text_size(theme::fs_12())
                .text_color(if active {
                    theme::text()
                } else {
                    theme::text_muted()
                })
                .hover(|s| s.bg(theme::wash_strong()).text_color(theme::text()))
                .tooltip(crate::workspace::tooltip(tip))
                .child(label)
                .on_click(cx.listener(move |this, _: &ClickEvent, _window, cx| {
                    cx.stop_propagation();
                    this.toggle_plugin_filter(&click_key, cx);
                }))
        });
        div()
            .id("plugin-filter-group")
            .a11y(gpui::Role::Group, t!("filters.plugins"))
            .flex()
            .flex_wrap()
            .items_center()
            .gap(theme::s_8())
            .child(
                div()
                    .text_size(theme::fs_12())
                    .text_color(theme::text_subtle())
                    .child(t!("filters.plugins").into_owned()),
            )
            .children(chips)
            .into_any_element()
    }

    /// A Type / Size / Date dropdown: "Type ⌄" when off; when set, a token "Type: Images ×".
    fn filter_button(&self, facet: Facet, at: bool, cx: &mut Context<Self>) -> AnyElement {
        let value = self.facet_value(facet);
        let set = value.is_some();
        let open = self.filter_menu == Some(facet);
        let name = facet_name(facet).into_owned();
        let spoken = value
            .clone()
            .unwrap_or_else(|| any_label(facet).into_owned());
        let remove = value.as_ref().map(|v| {
            let label = t!("filter.remove_named", name = format!("{name}: {v}")).into_owned();
            div()
                .id(match facet {
                    Facet::Type => "filter-type-clear",
                    Facet::Size => "filter-size-clear",
                    Facet::Date | Facet::Content => "filter-date-clear",
                })
                .a11y_button(label)
                .size(theme::s_24())
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .rounded(theme::r_4())
                .hover(|s| s.bg(theme::wash_strong()))
                .child(
                    svg()
                        .path(Icon::Close.path())
                        .size(theme::icon_sm())
                        .text_color(theme::text_muted()),
                )
                .tooltip(crate::workspace::tooltip(t!("filter.remove")))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    this.set_facet(facet, None, window, cx);
                }))
        });
        div()
            .id(facet_id(facet))
            .a11y_combo_named(name.clone(), spoken, open)
            .a11y_open_close(open, cx.entity().downgrade(), move |this, window, cx| {
                this.toggle_filter_menu(facet, true, window, cx);
            })
            .when(set, |d| d.aria_keyshortcuts("Delete"))
            .when(
                at && !open,
                gpui::StatefulInteractiveElement::aria_active_descendant,
            )
            .relative()
            .flex_none()
            .h(theme::h_ctl_md())
            .pl(theme::s_12())
            .pr(if set { theme::s_2() } else { theme::s_8() })
            .flex()
            .items_center()
            .gap(theme::s_6())
            .rounded(theme::r_8())
            .border_1()
            .cursor_pointer()
            .text_size(theme::fs_12())
            .text_color(theme::text())
            .whitespace_nowrap()
            .border_color(if at {
                theme::signal_line()
            } else if set {
                theme::clear()
            } else {
                theme::line_strong()
            })
            .when(set, |d| d.bg(theme::signal_wash()))
            .when(!set, |d| {
                d.bg(if open {
                    theme::wash_strong()
                } else {
                    theme::wash()
                })
                .hover(|s| s.bg(theme::wash_strong()))
            })
            .child(measure(
                &self.panel_geometry,
                Measured::Button(facet_slot(facet)),
            ))
            .child(div().child(if set { format!("{name}:") } else { name }))
            .when_some(value, |d, v| {
                d.child(
                    div()
                        .min_w_0()
                        .max_w(theme::filter_value_max_w())
                        .truncate()
                        .font_weight(theme::FW_STRONG)
                        .child(v),
                )
            })
            .when(!set, |d| d.child(chevron()))
            .children(remove)
            .on_click(cx.listener(move |this, e: &ClickEvent, window, cx| {
                this.toggle_filter_menu(facet, e.is_keyboard(), window, cx);
            }))
            .into_any_element()
    }

    /// Row `ix` of `facet`'s menu (`count` rows): a check on the current choice, `at` the
    /// keyboard row (`focused`: reported as focused).
    fn menu_row(
        facet: Facet,
        ix: usize,
        count: usize,
        choice: MenuChoice,
        focused: bool,
        at: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id((facet_id(facet), ix))
            .a11y(gpui::Role::ListBoxOption, choice.label.clone())
            .aria_selected(choice.selected)
            .aria_position_in_set(ix)
            .aria_size_of_set(count)
            .when(
                focused,
                gpui::StatefulInteractiveElement::aria_active_descendant,
            )
            .flex_none()
            .h(theme::h_ctl_md())
            .pl(theme::s_8())
            .pr(theme::s_16())
            .flex()
            .items_center()
            .gap(theme::s_8())
            .rounded(theme::r_4())
            .cursor_pointer()
            .text_size(theme::fs_13())
            .text_color(theme::text())
            .whitespace_nowrap()
            .hover(|s| s.bg(theme::wash()))
            .when(at, |d| d.bg(theme::wash_strong()))
            .child(
                svg()
                    .path(Icon::Check.path())
                    .flex_none()
                    .size(theme::icon())
                    .text_color(if choice.selected {
                        theme::signal()
                    } else {
                        theme::clear()
                    }),
            )
            .child(
                div()
                    .when(choice.selected, |d| d.font_weight(theme::FW_STRONG))
                    .child(choice.label),
            )
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.pick_menu_choice(facet, ix, window, cx);
            }))
            .into_any_element()
    }

    /// The open filter's menu, placed under its button. Drawn last inside the panel so it covers
    /// what is below; `keyboard`: the panel has focus (the cursor row is reported as focused).
    pub(super) fn render_filter_menu(
        &self,
        keyboard: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let facet = self.filter_menu?;
        let (left, top) = {
            let g = self.panel_geometry.borrow();
            let (panel, button) = (g.panel?, g.buttons[facet_slot(facet)]?);
            // Under the button, but not past the panel's right edge (the window edge may be
            // right there).
            let room = (panel.size.width - theme::filter_menu_w()).max(gpui::px(0.));
            (
                (button.left() - panel.left()).min(room),
                button.bottom() - panel.top() + theme::s_4(),
            )
        };
        let choices = self.menu_choices(facet);
        let count = choices.len();
        let mut rows: Vec<AnyElement> = Vec::with_capacity(count + 1);
        for (ix, choice) in choices.into_iter().enumerate() {
            let at = ix == self.menu_cursor;
            rows.push(Self::menu_row(
                facet,
                ix,
                count,
                choice,
                keyboard && at,
                self.menu_keys && at,
                cx,
            ));
            // "Any …" stands apart from the choices.
            if ix == 0 {
                rows.push(
                    div()
                        .flex_none()
                        .h(px(1.))
                        .my(theme::s_2())
                        .mx(theme::s_8())
                        .bg(theme::line())
                        .into_any_element(),
                );
            }
        }
        Some(
            div()
                .absolute()
                .left(left)
                .top(top)
                .child(
                    div()
                        .id(("filter-menu", facet_slot(facet)))
                        .a11y(gpui::Role::ListBox, facet_name(facet).into_owned())
                        .aria_size_of_set(count)
                        .occlude()
                        .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                        })
                        // A press anywhere else closes it, like any menu. Its own button is left
                        // to the button's click, which closes it (closing here would reopen it).
                        .on_mouse_down_out({
                            let geometry = Rc::clone(&self.panel_geometry);
                            cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                                let on_button = geometry.borrow().buttons[facet_slot(facet)]
                                    .is_some_and(|b| b.contains(&e.position));
                                if !on_button && this.filter_menu == Some(facet) {
                                    this.filter_menu = None;
                                    cx.notify();
                                }
                            })
                        })
                        .min_w(theme::filter_menu_w())
                        .p(theme::s_4())
                        .flex()
                        .flex_col()
                        .gap(theme::s_2())
                        .rounded(theme::r_8())
                        .border_1()
                        .border_color(theme::line())
                        .bg(theme::overlay())
                        .shadow(theme::elev_2())
                        .children(rows)
                        .with_animation(
                            ("filter-menu-appear", facet_slot(facet)),
                            crate::motion::enter(),
                            |el, t| crate::motion::slide_in(el, t, 0., -crate::motion::NUDGE),
                        ),
                )
                .into_any_element(),
        )
    }

    /// "Search file contents" switch, with what it does or why it can't be used here.
    fn contents_row(&self, at: bool, cx: &mut Context<Self>) -> AnyElement {
        let on = iq::has_content_term(&self.query);
        let usable = self.contents_usable();
        let label = t!("filter.contents_tip").into_owned();
        let detail = self
            .contents_unavailable()
            .unwrap_or_else(|| t!("filter.contents_desc"))
            .into_owned();
        div()
            .id("filter-contents")
            .a11y(gpui::Role::Switch, label.clone())
            .aria_toggled(crate::a11y::toggled(on))
            .aria_description(detail.clone())
            .a11y_disabled(!usable)
            .when(at, gpui::StatefulInteractiveElement::aria_active_descendant)
            .min_h(theme::h_ctl())
            // The text lines up with the rest of the panel; hover and focus reach past it.
            .mx(-theme::s_8())
            .px(theme::s_8())
            .py(theme::s_4())
            .flex()
            .items_center()
            .gap(theme::s_12())
            .rounded(theme::r_8())
            .border_1()
            .border_color(if at {
                theme::signal_line()
            } else {
                theme::clear()
            })
            .when(usable, |d| {
                d.cursor_pointer().hover(|s| s.bg(theme::wash()))
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_size(theme::fs_13())
                            .text_color(if usable {
                                theme::text()
                            } else {
                                theme::text_muted()
                            })
                            .child(label),
                    )
                    .child(
                        div()
                            .text_size(theme::fs_12())
                            .text_color(theme::text_subtle())
                            .child(detail),
                    ),
            )
            .child(switch_look(on, usable))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                if this.contents_usable() {
                    this.panel_cursor = PanelItem::Contents;
                    this.toggle_contents(window, cx);
                }
            }))
            .into_any_element()
    }

    /// Content search in this folder is running.
    pub(crate) const fn content_searching(&self) -> bool {
        self.content_filter.is_some() && self.filter_inflight.is_some()
    }

    /// Context bar text for a content search in this folder.
    pub(super) fn content_info(&self) -> Option<String> {
        let filter = self.content_filter.as_ref()?;
        let read = filter.read.load(Ordering::Relaxed);
        let total = filter.total.load(Ordering::Relaxed);
        Some(if self.content_searching() {
            t!(
                "info.content_reading",
                read = arke_core::format::format_count(read),
                total = arke_core::format::format_count(total)
            )
            .into_owned()
        } else {
            tn!("info.content_read", total).into_owned()
        })
    }

    /// Starts reading this folder's files for `query`'s content text; matches stream into the
    /// filtered list. Replacing or dropping `content_filter` stops it.
    #[allow(clippy::too_many_lines, reason = "content filter entry strings cancel, state and read task setup")]
    pub(super) fn start_content_filter(
        &mut self,
        key: FilterKey,
        entries: Arc<Vec<Entry>>,
        query: Query,
        cx: &mut Context<Self>,
    ) {
        let (Some(matcher), Some(dir)) = (
            query.content_needle().and_then(ContentMatcher::new),
            self.model.as_ref().map(|m| m.path.clone()),
        ) else {
            return;
        };
        // On a server every file would be downloaded: no matches, and say why.
        if arke_core::remote::is_remote(&dir) {
            self.content_filter = None;
            self.filter_inflight = None;
            self.filtered = Some(Filtered {
                key,
                entries: Arc::default(),
            });
            self.notice = Some(t!("filter.contents_remote").into_owned());
            cx.notify();
            return;
        }
        let filter = ContentFilter {
            cancel: Arc::new(AtomicBool::new(false)),
            read: Arc::new(AtomicUsize::new(0)),
            total: Arc::new(AtomicUsize::new(0)),
        };
        let (cancel, read, total) = (
            Arc::clone(&filter.cancel),
            Arc::clone(&filter.read),
            Arc::clone(&filter.total),
        );
        self.content_filter = Some(filter);
        // Start empty: the last query's matches would be wrong for this one.
        self.filtered = Some(Filtered {
            key: key.clone(),
            entries: Arc::default(),
        });
        self.filter_inflight = Some(key.clone());
        let fs = Arc::clone(&self.services.fs);
        // 插件文本抽取器快照随内容过滤线程走：只对内置不支持的扩展名调用。
        let service = crate::plugins::PluginService::global(cx);
        let extractors = Arc::new(
            service
                .as_ref()
                .map_or_else(Vec::new, |s| s.contributions().extractors),
        );
        let (tx, rx) = flume::unbounded::<Found>();
        spawn_thread("content-filter", move || {
            let candidates: Vec<Entry> = filter_by_query(&entries, &query)
                .unwrap_or_default()
                .into_iter()
                .filter(|entry| {
                    worth_reading(entry) || extractor_for(entry, &extractors).is_some()
                })
                .collect();
            total.store(candidates.len(), Ordering::Relaxed);
            let _ = tx.send(Found::Progress);
            read_candidates(
                &*fs,
                &matcher,
                &dir,
                &candidates,
                &cancel,
                &read,
                &tx,
                service.as_ref(),
                &extractors,
            );
            if !cancel.load(Ordering::Relaxed) {
                let _ = tx.send(Found::Done);
            }
        });
        self.filter_task = Some(cx.spawn(async move |this, cx| {
            let mut found: Vec<(usize, Entry)> = Vec::new();
            loop {
                let mut done = rx
                    .recv_async()
                    .await
                    .map_or(true, |msg| take(msg, &mut found));
                // Take whatever else is ready, so matches arrive in batches.
                while !done && let Ok(msg) = rx.try_recv() {
                    done = take(msg, &mut found);
                }
                let entries = Arc::new(found.iter().map(|(_, e)| e.clone()).collect());
                let current = this
                    .update(cx, |this, cx| {
                        if this.filter_inflight.as_ref() != Some(&key) {
                            return false;
                        }
                        this.filtered = Some(Filtered {
                            key: key.clone(),
                            entries,
                        });
                        if done {
                            this.filter_inflight = None;
                        }
                        this.drop_filtered_out();
                        this.resolve_cursor();
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !current || done {
                    return;
                }
                cx.background_executor().timer(STREAM_EVERY).await;
            }
        }));
    }

    /// 同步插件声明的目录过滤器（修订号变化时刷新）；插件禁用/卸载后失效的激活芯片被移除并取消求值。
    pub(super) fn sync_plugin_filters(&mut self, cx: &mut Context<Self>) {
        let service = crate::plugins::PluginService::global(cx);
        let revision = service
            .as_ref()
            .map_or(0, crate::plugins::PluginService::revision);
        if self.plugin_filters_revision == Some(revision) {
            return;
        }
        self.plugin_filters_revision = Some(revision);
        let contributions = service.as_ref().map_or_else(
            crate::plugins::PluginContributions::default,
            crate::plugins::PluginService::contributions,
        );
        self.plugin_filters = contributions.filters;
        let keys: std::collections::BTreeSet<String> = self
            .plugin_filters
            .iter()
            .map(crate::plugins::PluginFilterContribution::stable_id)
            .collect();
        let before = self.active_plugin_filters.len();
        self.active_plugin_filters.retain(|key| keys.contains(key));
        if self.active_plugin_filters.len() != before {
            if let Some(cancel) = self.plugin_filter_cancel.take() {
                cancel.store(true, Ordering::SeqCst);
            }
            self.plugin_filter_results = None;
            self.plugin_filter_inflight = None;
            self.plugin_filter_task = None;
            self.plugin_filter_serial += 1;
        }
    }

    /// 当前激活插件过滤器对应的求值键；搜索模式、列视图、无模型或没有激活过滤器时为 `None`。
    pub(super) fn plugin_filter_key(&self) -> Option<PluginFilterKey> {
        if self.search_mode || self.active_plugin_filters.is_empty() {
            return None;
        }
        let model = self.model.as_ref()?;
        let filters: Vec<String> = self
            .plugin_filters
            .iter()
            .map(crate::plugins::PluginFilterContribution::stable_id)
            .filter(|key| self.active_plugin_filters.contains(key))
            .collect();
        if filters.is_empty() {
            return None;
        }
        Some(PluginFilterKey {
            generation: model.generation,
            version: model.version,
            sorted_by: model.sorted_by,
            query: self.query.clone(),
            filters,
        })
    }

    /// 切换插件过滤器芯片：更新激活集合，立即取消旧求值并重新在后台求值。
    pub(crate) fn toggle_plugin_filter(&mut self, key: &str, cx: &mut Context<Self>) {
        if !self.active_plugin_filters.remove(key) {
            self.active_plugin_filters.insert(key.to_owned());
        }
        if let Some(cancel) = self.plugin_filter_cancel.take() {
            cancel.store(true, Ordering::SeqCst);
        }
        self.plugin_filter_results = None;
        self.plugin_filter_inflight = None;
        self.plugin_filter_task = None;
        self.plugin_filter_serial += 1;
        self.ensure_plugin_filters(cx);
        if let Some(view) = self.view() {
            self.selection.retain_visible(&view);
            self.click_select = None;
        }
        self.resolve_cursor();
        cx.notify();
    }

    /// 确保当前目录的插件过滤器正在求值或已有最新结果；超时、报错或禁用时静默降级为不过滤。
    pub(super) fn ensure_plugin_filters(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self.plugin_filter_key() else {
            if let Some(cancel) = self.plugin_filter_cancel.take() {
                cancel.store(true, Ordering::SeqCst);
            }
            self.plugin_filter_task = None;
            self.plugin_filter_inflight = None;
            self.plugin_filter_results = None;
            return;
        };
        if self
            .plugin_filter_results
            .as_ref()
            .is_some_and(|result| result.key == key)
            || self.plugin_filter_inflight.as_ref() == Some(&key)
        {
            return;
        }
        let Some(service) = crate::plugins::PluginService::global(cx) else {
            return;
        };
        let Some(model) = self.model.as_ref() else {
            return;
        };
        let entries = Arc::clone(&model.entries);
        let dir = model.path.clone();
        let query_text = self.query.clone();
        let active: Vec<crate::plugins::PluginFilterContribution> = self
            .plugin_filters
            .iter()
            .filter(|filter| self.active_plugin_filters.contains(&filter.stable_id()))
            .cloned()
            .collect();
        if active.is_empty() {
            return;
        }
        if let Some(cancel) = self.plugin_filter_cancel.take() {
            cancel.store(true, Ordering::SeqCst);
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.plugin_filter_cancel = Some(Arc::clone(&cancel));
        self.plugin_filter_serial += 1;
        let serial = self.plugin_filter_serial;
        self.plugin_filter_inflight = Some(key.clone());
        self.plugin_filter_task = Some(cx.spawn(async move |this, cx| {
            let worker = service.clone();
            let eval_key = key.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    evaluate_plugin_filters(
                        &worker,
                        &dir,
                        &entries,
                        &query_text,
                        &active,
                        &cancel,
                    )
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.plugin_filter_serial != serial
                    || this.plugin_filter_inflight.as_ref() != Some(&eval_key)
                {
                    return;
                }
                this.plugin_filter_inflight = None;
                this.plugin_filter_task = None;
                if this.plugin_filter_key().as_ref() == Some(&eval_key) {
                    this.plugin_filter_results = Some(PluginFiltered {
                        key: eval_key,
                        entries: Arc::new(result),
                    });
                    if let Some(view) = this.view() {
                        this.selection.retain_visible(&view);
                        this.click_select = None;
                    }
                    this.resolve_cursor();
                }
                cx.notify();
            });
        }));
    }
}

/// 后台求值启用的插件过滤器：对每个插件一次性批量调用 `match-filter`（500 ms 超时）；
/// 不适用（扩展名/目标类型不符）的条目视为通过，超时或失败时该插件整体降级为不过滤。
fn evaluate_plugin_filters(
    service: &crate::plugins::PluginService,
    dir: &std::path::Path,
    entries: &[Entry],
    query_text: &str,
    active: &[crate::plugins::PluginFilterContribution],
    cancel: &Arc<AtomicBool>,
) -> Vec<Entry> {
    // 先与内置名称/拼音过滤正交叠加，再套用插件过滤器谓词。
    let base: Vec<Entry> = if query_text.trim().is_empty() {
        entries.to_vec()
    } else {
        let parsed = Query::parse(query_text, crate::win::clock());
        if parsed.is_empty() {
            entries.to_vec()
        } else {
            filter_by_query(entries, &parsed).unwrap_or_else(|| entries.to_vec())
        }
    };
    let mut keep: Vec<bool> = vec![true; base.len()];
    // 按插件分组：同一插件的多个激活过滤器共享一次批量调用。
    let mut plugins: Vec<&str> = Vec::new();
    for filter in active {
        if !plugins.contains(&filter.plugin_id.as_str()) {
            plugins.push(filter.plugin_id.as_str());
        }
    }
    for plugin_id in plugins {
        let plugin_filters: Vec<&crate::plugins::PluginFilterContribution> = active
            .iter()
            .filter(|filter| filter.plugin_id == plugin_id)
            .collect();
        let mut indices = Vec::new();
        let mut files = Vec::new();
        for (ix, entry) in base.iter().enumerate() {
            if !keep[ix] || cancel.load(Ordering::Relaxed) {
                continue;
            }
            let is_dir = entry.is_dir_like();
            let ext = entry_extension(entry);
            let applicable = plugin_filters
                .iter()
                .any(|filter| arke_plugins::filter_matches(&filter.filter, is_dir, ext));
            if applicable {
                indices.push(ix);
                files.push(super::plugin_columns::file_ref(dir, entry));
            }
        }
        if files.is_empty() {
            continue;
        }
        match service.match_filter_blocking(
            plugin_id,
            &files,
            arke_plugins::SEARCH_QUERY_TIMEOUT,
            cancel,
        ) {
            Ok(verdicts) if verdicts.len() == files.len() => {
                for (ix, verdict) in indices.into_iter().zip(verdicts) {
                    if !verdict {
                        keep[ix] = false;
                    }
                }
            }
            Ok(_) => {
                log::debug!("plugin filter {plugin_id}: verdict count mismatch, keeping all");
            }
            Err(err) => {
                log::debug!("plugin filter {plugin_id} unavailable: {err}");
            }
        }
    }
    base.into_iter()
        .zip(keep)
        .filter(|(_, keep)| *keep)
        .map(|(entry, _)| entry)
        .collect()
}

/// 条目的扩展名（目录或无扩展名时为 `None`）。
fn entry_extension(entry: &Entry) -> Option<&str> {
    if entry.is_dir_like() {
        return None;
    }
    let ext = entry.extension();
    (!ext.is_empty()).then_some(ext)
}

/// 匹配该条目的文本抽取器：仅限本地普通文件、大小 1..=4 MiB。
fn extractor_for<'a>(
    entry: &Entry,
    extractors: &'a [crate::plugins::PluginTextExtractorContribution],
) -> Option<&'a crate::plugins::PluginTextExtractorContribution> {
    if entry.kind != arke_core::EntryKind::File
        || entry.is_cloud_placeholder()
        || entry.size == 0
        || entry.size > arke_plugins::MAX_EXTRACT_TEXT_BYTES as u64
    {
        return None;
    }
    let ext = entry_extension(entry);
    extractors
        .iter()
        .find(|extractor| arke_plugins::text_extractor_matches(&extractor.extractor, ext))
}

/// Reads `candidates` (files in `dir`) for `matcher`, sending matches and progress to `tx`. On a
/// file server each file waits on a round trip: several are read at once. Matches carry their
/// place in the folder, so the list keeps the folder's order.
#[allow(clippy::too_many_arguments, reason = "candidate reader needs shared progress, cancel and extractor config")]
fn read_candidates(
    fs: &dyn arke_core::Fs,
    matcher: &ContentMatcher,
    dir: &std::path::Path,
    candidates: &[Entry],
    cancel: &Arc<AtomicBool>,
    read: &AtomicUsize,
    tx: &flume::Sender<Found>,
    service: Option<&crate::plugins::PluginService>,
    extractors: &[crate::plugins::PluginTextExtractorContribution],
) {
    let readers = if arke_core::fs::is_network_path(dir) {
        NET_READERS
    } else {
        1
    };
    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..readers.min(candidates.len()) {
            let next = &next;
            scope.spawn(move || {
                let mut last = Instant::now();
                loop {
                    let at = next.fetch_add(1, Ordering::Relaxed);
                    let Some(entry) = candidates.get(at) else {
                        return;
                    };
                    if cancel.load(Ordering::Relaxed) {
                        return;
                    }
                    let path = dir.join(&*entry.name);
                    let hit = if worth_reading(entry) {
                        matcher.find_in(fs, &path, cancel.as_ref())
                    } else if let Some(ext) = extractor_for(entry, extractors) {
                        // 内置不支持的扩展名：交给匹配的文本抽取器（1 s 超时），失败回退忽略。
                        if let Some(service) = service
                            && let Ok(text) = service.extract_text_blocking(
                                &ext.plugin_id,
                                &super::plugin_columns::file_ref(dir, entry),
                                arke_plugins::EXTRACT_TEXT_TIMEOUT,
                                cancel,
                            )
                        {
                            matcher.find_in_text(&text)
                        } else {
                            log::debug!(
                                "text extractor {} ({}) skipped {}",
                                ext.extractor.id,
                                ext.plugin_name,
                                entry.name
                            );
                            None
                        }
                    } else {
                        None
                    };
                    read.fetch_add(1, Ordering::Relaxed);
                    if hit.is_some() {
                        let _ = tx.send(Found::Match(at, entry.clone()));
                    } else if last.elapsed() >= STREAM_EVERY {
                        let _ = tx.send(Found::Progress);
                        last = Instant::now();
                    }
                }
            });
        }
    });
}

/// Adds a match in its place in the folder; true once the readers are done.
fn take(msg: Found, found: &mut Vec<(usize, Entry)>) -> bool {
    match msg {
        Found::Match(at, entry) => {
            let place = found.partition_point(|(i, _)| *i < at);
            found.insert(place, (at, entry));
            false
        }
        Found::Progress => false,
        Found::Done => true,
    }
}

/// The term a Type choice writes.
const fn type_term(t: TypeFilter) -> &'static str {
    match t {
        TypeFilter::Folder => "type:folder",
        TypeFilter::Document => "type:document",
        TypeFilter::Image => "type:image",
        TypeFilter::Audio => "type:audio",
        TypeFilter::Video => "type:video",
        TypeFilter::Archive => "type:archive",
        TypeFilter::Code => "type:code",
        TypeFilter::Executable => "type:app",
    }
}

/// Down chevron of a closed dropdown.
fn chevron() -> impl IntoElement {
    svg()
        .path(Icon::ChevronRight.path())
        .flex_none()
        .size(theme::icon_sm())
        .text_color(theme::text_muted())
        .with_transformation(gpui::Transformation::rotate(gpui::radians(
            std::f32::consts::FRAC_PI_2,
        )))
}

/// A switch drawn like the settings switches; the row around it takes the click.
fn switch_look(on: bool, usable: bool) -> impl IntoElement {
    div()
        .flex_none()
        .w(crate::theme::scaled_px(40.))
        .h(crate::theme::scaled_px(20.))
        .flex()
        .items_center()
        .px(crate::theme::scaled_px(3.))
        .rounded(theme::R_FULL)
        .border_1()
        .border_color(if on {
            theme::clear()
        } else {
            theme::line_strong()
        })
        .bg(if on {
            theme::signal()
        } else {
            theme::wash_strong()
        })
        .when(!usable, |d| d.opacity(0.4))
        .child(
            div()
                .size(crate::theme::scaled_px(14.))
                .rounded(theme::R_FULL)
                .ml(px(if on { 18. } else { 0. }))
                .bg(if on {
                    theme::on_signal()
                } else {
                    theme::text_muted()
                }),
        )
}

#[cfg(test)]
impl Explorer {
    /// 搜索面板的 bounds 和 `facet` 的按钮，取上一帧绘制值。
    pub(crate) fn panel_geometry_for_test(
        &self,
        facet: Facet,
    ) -> (Option<Bounds<Pixels>>, Option<Bounds<Pixels>>) {
        let g = self.panel_geometry.borrow();
        (g.panel, g.buttons[facet_slot(facet)])
    }

    /// 当前已同步的插件过滤器稳定键（`plugin:<plugin_id>:<filter_id>`）。
    pub(crate) fn plugin_filter_keys_for_test(&self) -> Vec<String> {
        self.plugin_filters
            .iter()
            .map(crate::plugins::PluginFilterContribution::stable_id)
            .collect()
    }

    /// 插件过滤器求值结束（结果已落地，或已降级）。
    pub(crate) fn plugin_filter_done_for_test(&self) -> bool {
        self.plugin_filter_inflight.is_none() && self.plugin_filter_results.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menus_start_with_any_and_keep_typed_terms() {
        let off = choices(
            Facet::Size,
            &FacetState::<SizePreset>::Off,
            &SizePreset::ALL,
            size_label,
            SizePreset::term,
        );
        assert_eq!(off.len(), 1 + SizePreset::ALL.len());
        assert!(off[0].selected && off[0].term.is_none());
        let preset = choices(
            Facet::Size,
            &FacetState::Preset(SizePreset::Over1Gb),
            &SizePreset::ALL,
            size_label,
            SizePreset::term,
        );
        let picked: Vec<Option<&str>> = preset
            .iter()
            .filter(|c| c.selected)
            .map(|c| c.term.as_deref())
            .collect();
        assert_eq!(picked, [Some("size:>1gb")]);
        let custom = choices(
            Facet::Size,
            &FacetState::<SizePreset>::Custom("size:>5mb".into()),
            &SizePreset::ALL,
            size_label,
            SizePreset::term,
        );
        assert_eq!(custom[1].term.as_deref(), Some("size:>5mb"));
        assert!(custom[1].selected && !custom[0].selected);
    }

    #[test]
    fn type_terms_round_trip_through_the_query() {
        for t in TypeFilter::ALL {
            assert_eq!(iq::type_state(type_term(t)), FacetState::Preset(t), "{t:?}");
        }
    }
}
