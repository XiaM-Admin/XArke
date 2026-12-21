//! Contents of one tab: toolbar (back/forward/up/refresh, path bar, filter box), sidebar,
//! virtualized file list (or subfolder search results) and status bar. The tab strip lives in
//! `workspace.rs`.
//!
//! Everything here runs on the UI thread and must not do file system or Shell I/O.
//! Directory I/O goes through `DirService`, search through `SearchService`, and Shell calls run
//! on background threads. Results come back over flume channels and are handled in `handle_event`.

use rust_i18n::t;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use arke_core::filter::filter_by_query;
use arke_core::index_query::{Clock, Facet, Query};
use arke_core::net::FailKind;
use arke_core::network_cache::NetworkCache;
use arke_core::service::{CacheDisposition, resort};
use arke_core::{
    DeltaOutcome, DirModel, DirService, Entry, Fs, Gen, History, IoEvent, ListOptions, ListTiming,
    Location, NavKind, NavPage, SearchHit, SearchResults, SearchService, Selection, SortColumn,
    SortSpec, TypeAhead,
};
use gpui::{
    App, Context, Entity, EventEmitter, FocusHandle, Focusable, KeyBinding, KeyDownEvent,
    MouseDownEvent, Pixels, ScrollStrategy, SharedString, Subscription, Task,
    UniformListScrollHandle, Window, actions, prelude::*, px,
};

#[path = "explorer_menu.rs"]
mod menu;
#[cfg(test)]
pub(crate) use menu::{
    ContextMenu as ContextMenuForTest, MenuCommand, MenuEntry as MenuEntryForTest,
};
#[path = "explorer_checks.rs"]
mod checks;
#[path = "explorer_cloud.rs"]
mod cloud;
#[path = "explorer_columns.rs"]
mod columns;
#[path = "explorer_compare.rs"]
mod compare;
#[path = "explorer_confirm.rs"]
mod confirm;
#[path = "explorer_details.rs"]
mod details;
#[path = "explorer_plugin_columns.rs"]
mod plugin_columns;
#[path = "explorer_dnd.rs"]
mod dnd;
#[path = "explorer_filters.rs"]
mod filters;
#[path = "explorer_fold.rs"]
mod fold;
#[path = "explorer_folder_view.rs"]
mod folder_view;
#[path = "explorer_groups.rs"]
pub(crate) mod groups;
#[path = "explorer_icons.rs"]
mod icons;
#[path = "explorer_layout.rs"]
mod layout;
#[path = "explorer_localized.rs"]
mod localized_names;
#[path = "explorer_mail.rs"]
mod mail_view;
#[path = "explorer_markdown.rs"]
mod markdown_view;
#[path = "explorer_marquee.rs"]
mod marquee;
#[path = "explorer_opcenter.rs"]
mod op_view;
#[path = "explorer_ops.rs"]
pub(crate) mod ops;
#[path = "explorer_path.rs"]
mod path_bar;
#[path = "explorer_preview.rs"]
mod preview;
#[path = "explorer_rich.rs"]
mod rich;
#[path = "explorer_scope.rs"]
pub(crate) mod scope;
#[path = "explorer_search_select.rs"]
pub(crate) mod search_select;
#[path = "explorer_shelf.rs"]
mod shelf_ops;
#[path = "explorer_similar.rs"]
pub(crate) mod similar;
#[path = "explorer_sizes.rs"]
mod sizes;
#[path = "explorer_sortopts.rs"]
mod sortopts;
#[path = "explorer_toolbar.rs"]
mod toolbar;
#[path = "explorer_topbar.rs"]
mod top_bar;
#[path = "explorer_tree.rs"]
mod tree;
#[cfg(test)]
pub(crate) use sizes::FolderSize;
#[path = "explorer_view.rs"]
mod view;
#[path = "explorer_viewopts.rs"]
mod viewopts;

pub(crate) use dnd::{
    DragPreview, DraggedFiles, DraggingOutside, PendingDragOut, RightDrag, ShelfDrag, accepts_drop,
    drop_external_into, drop_into, hold_temp_drop, new_drop_folder, report_drop_target, stop_drag,
};
pub(crate) use icons::IconSize;
pub(crate) use layout::{SharedPreview, shared_preview};
pub(crate) use menu::{app_name, open_with_list, pin_is_submenu};
// Tests read the mode through this path; the app itself names `preview::LookMode`.
#[cfg(test)]
pub(crate) use preview::LookMode;
#[cfg(test)]
pub(crate) use preview::PreviewBody;
#[cfg(test)]
pub(crate) use preview::VideoUiState;
#[cfg(test)]
pub(crate) use preview::{Saved, saved_since, take_built_rows_for_test, take_decor_for_test};
pub(crate) use top_bar::TitleLayout;

pub(crate) use ops::commit_problem;
pub(crate) use ops::{
    CopyFiles, CutFiles, DeleteFiles, NewFolder, PasteFiles, RedoFileOp, RedoStack, RenameFile,
    UndoFileOp, UndoHistory,
};
#[cfg(test)]
pub(crate) use ops::{changes_share_list, typing_problem};
pub(crate) use view::{caption_buttons, error_toast, ghost_button, kind_icon, tooltip};

use crate::bench::{Bench, BenchStep};
use crate::media::MediaStore;
use crate::press_guard::is_double_click;
use crate::settings::{CtrlDoubleClickTab, Density, SettingsStore};
use crate::shell::{Place, Shell};
use crate::text_input::{InputEvent, TextInput};
use crate::theme;

actions!(
    explorer,
    [
        SelectPrev,
        SelectNext,
        SelectPageUp,
        SelectPageDown,
        SelectFirst,
        SelectLast,
        ExtendPrev,
        ExtendNext,
        ExtendPageUp,
        ExtendPageDown,
        ExtendFirst,
        ExtendLast,
        SelectAll,
        ToggleCursor,
        Escape,
        OpenSelected,
        OpenInNewTab,
        /// Alt+Enter: the Properties window for the selection.
        ShowProperties,
        OpenLocation,
        GoUp,
        GoBack,
        GoForward,
        Refresh,
        FocusPathBar,
        FocusFilter,
        FocusSearch,
        /// Ctrl+K: the search box, searching the whole computer.
        FocusComputerSearch,
        ToggleSearchMode,
        ToggleHidden,
        /// Ctrl+Shift+C: quoted paths of the selection, one per line, or the current folder if
        /// nothing is selected.
        CopyAsPath,
        MoveLeft,
        MoveRight,
        ViewDetails,
        /// Large icons (Ctrl+Shift+2).
        ViewIcons,
        /// Extra large icons (Ctrl+Shift+1).
        ViewIconsExtraLarge,
        /// Medium icons (Ctrl+Shift+3).
        ViewIconsMedium,
        /// Small icons (Ctrl+Shift+4).
        ViewIconsSmall,
        ViewColumns,
        /// Details view: folders expand in the list (setting, also in the view options flyout).
        ToggleTree,
        CopyToPeer,
        MoveToPeer,
        FocusOtherPane,
        /// Ctrl+Shift+A: put the selection on the shelf.
        AddToShelf,
        /// Ctrl+= / Ctrl+- / Ctrl+0 in Quick Look: zoom the preview in, out, back to normal.
        LookZoomIn,
        LookZoomOut,
        LookZoomReset,
        /// Ctrl+Shift++ / Ctrl+Shift+- in Quick Look: turn a picture or PDF page a quarter turn.
        LookRotateRight,
        LookRotateLeft,
        /// F11 in Quick Look on a video: the window goes fullscreen over the card, and back.
        ToggleLookFullscreen,
        /// Ctrl+E in Quick Look on text: edit the file in place, and back to reading.
        TextEdit,
        /// Ctrl+S while editing Quick Look's text: write the buffer back to the file.
        TextSave,
        /// Ctrl+Z / Ctrl+Y while editing Quick Look's text.
        TextUndo,
        TextRedo,
    ]
);

pub(crate) fn bind_keys(cx: &mut App) {
    path_bar::bind_keys(cx);
    crate::properties::bind_keys(cx);
    let list = Some("FileList");
    let root = Some("Explorer");
    // The pane-wide Escape must not shadow the toolbar row's and its flyouts' own key listeners:
    // GPUI dispatches matched actions before `on_key_down` listeners, so those keep their Esc.
    let root_escape = Some("Explorer && !Toolbar && !ToolbarFlyout");
    let filter = Some("FilterBar");
    cx.bind_keys([
        KeyBinding::new("up", SelectPrev, list),
        KeyBinding::new("down", SelectNext, list),
        KeyBinding::new("pageup", SelectPageUp, list),
        KeyBinding::new("pagedown", SelectPageDown, list),
        KeyBinding::new("home", SelectFirst, list),
        KeyBinding::new("end", SelectLast, list),
        KeyBinding::new("shift-up", ExtendPrev, list),
        KeyBinding::new("shift-down", ExtendNext, list),
        KeyBinding::new("shift-pageup", ExtendPageUp, list),
        KeyBinding::new("shift-pagedown", ExtendPageDown, list),
        KeyBinding::new("shift-home", ExtendFirst, list),
        KeyBinding::new("shift-end", ExtendLast, list),
        KeyBinding::new("ctrl-a", SelectAll, list),
        KeyBinding::new("ctrl-space", ToggleCursor, list),
        KeyBinding::new("escape", Escape, list),
        // Esc and F11 also work from the title row and anywhere else in the pane's context.
        // The row and its flyouts handle Esc themselves (see `root_escape`).
        KeyBinding::new("escape", Escape, root_escape),
        KeyBinding::new("enter", OpenSelected, list),
        KeyBinding::new("ctrl-enter", OpenInNewTab, list),
        KeyBinding::new("alt-enter", ShowProperties, list),
        KeyBinding::new("shift-enter", OpenLocation, list),
        KeyBinding::new("backspace", GoUp, list),
        // Grid view: move one cell left or right (no-op in details view).
        // Details view with the folder tree on: expand/collapse.
        KeyBinding::new("left", MoveLeft, list),
        KeyBinding::new("right", MoveRight, list),
        // Dual pane: Alt+C copies and Alt+M moves to the other side (as in OneCommander). Tab and
        // Shift+Tab reach the other pane as the next and previous stop (`workspace.rs`), so
        // there is no separate key to switch (`FocusOtherPane` stays as a command).
        // Total Commander's F5/F6 are avoided on purpose: F5 is refresh on Windows, and a slip
        // would copy files.
        // Without a split these keys fall through to other handlers.
        KeyBinding::new("alt-c", CopyToPeer, list),
        KeyBinding::new("alt-m", MoveToPeer, list),
        // Only while Quick Look is open; otherwise they pass on.
        KeyBinding::new("ctrl-=", LookZoomIn, list),
        KeyBinding::new("ctrl--", LookZoomOut, list),
        KeyBinding::new("ctrl-0", LookZoomReset, list),
        // Ctrl+Shift+= / Ctrl+Shift+- turn a picture or a PDF page; bound below through
        // KeyBinding::load, because Windows reports those keys as `+` and `_`, without Shift.
        KeyBinding::new("f11", ToggleLookFullscreen, list),
        KeyBinding::new("f11", ToggleLookFullscreen, root),
        // Quick Look's text editor: reading stays the default, Ctrl+E opens the caret. Ctrl+S and
        // Ctrl+Z / Ctrl+Y only act while editing, and pass on to the file operations otherwise.
        KeyBinding::new("ctrl-e", TextEdit, list),
        KeyBinding::new("ctrl-s", TextSave, list),
        KeyBinding::new("ctrl-z", TextUndo, list),
        KeyBinding::new("ctrl-y", TextRedo, list),
        // Down in the filter box moves focus to the list.
        KeyBinding::new("down", SelectNext, filter),
        KeyBinding::new("alt-up", GoUp, root),
        KeyBinding::new("alt-left", GoBack, root),
        KeyBinding::new("alt-right", GoForward, root),
        KeyBinding::new("f5", Refresh, root),
        KeyBinding::new("ctrl-r", Refresh, root),
        KeyBinding::new("ctrl-l", FocusPathBar, root),
        KeyBinding::new("alt-d", FocusPathBar, root),
        KeyBinding::new("ctrl-f", FocusFilter, root),
        KeyBinding::new("ctrl-shift-f", FocusSearch, root),
        KeyBinding::new("ctrl-k", FocusComputerSearch, root),
        KeyBinding::new("alt-s", ToggleSearchMode, root),
        KeyBinding::new("ctrl-h", ToggleHidden, root),
        KeyBinding::new("ctrl-shift-c", CopyAsPath, root),
        KeyBinding::new("ctrl-shift-a", AddToShelf, root),
    ]);
    // Same as Explorer: Ctrl+Shift+6 details, Ctrl+Shift+1/2/3/4 extra large, large, medium and
    // small icons.
    // On Windows Shift+digit produces a symbol (Shift+2 = @) and Shift+= / Shift+- produce `+`
    // and `_`. KeyBinding::new doesn't map that, so KeyBinding::load is needed to apply the
    // platform keyboard mapping or the keys never match.
    let platform_bindings: Vec<KeyBinding> = [
        (
            "ctrl-shift-6",
            "Explorer",
            Box::new(ViewDetails) as Box<dyn gpui::Action>,
        ),
        ("ctrl-shift-1", "Explorer", Box::new(ViewIconsExtraLarge)),
        ("ctrl-shift-2", "Explorer", Box::new(ViewIcons)),
        ("ctrl-shift-3", "Explorer", Box::new(ViewIconsMedium)),
        ("ctrl-shift-4", "Explorer", Box::new(ViewIconsSmall)),
        // Quick Look's quarter turns, reachable from anywhere in the pane.
        ("ctrl-shift-=", "Explorer", Box::new(LookRotateRight)),
        ("ctrl-shift--", "Explorer", Box::new(LookRotateLeft)),
    ]
    .into_iter()
    .filter_map(|(keys, context, action)| {
        let context = gpui::KeyBindingContextPredicate::parse(context)
            .ok()
            .map(std::rc::Rc::new);
        KeyBinding::load(keys, action, context, false, None, cx).ok()
    })
    .collect();
    cx.bind_keys(platform_bindings);
    // The mapped bindings above only cover what Windows reports after the keyboard mapper ran
    // (`Ctrl++` / `Ctrl+_`, Shift cleared). The keypad keeps Shift down and reports `+` / `-`
    // (`Ctrl+Shift++` / `Ctrl+Shift+-`), and an unmapped keystroke — tests, or a layout where the
    // mapper could not place `=` / `-` — arrives with the raw symbol. Bind those shapes too, so
    // every Windows event a rotate key produces reaches the same action.
    #[cfg(target_os = "windows")]
    cx.bind_keys([
        KeyBinding::new("ctrl-+", LookRotateRight, root),
        KeyBinding::new("ctrl-_", LookRotateLeft, root),
        KeyBinding::new("ctrl-shift-+", LookRotateRight, root),
        KeyBinding::new("ctrl-shift--", LookRotateLeft, root),
    ]);
    scope::bind_keys(cx);
    ops::bind_keys(cx);
    confirm::bind_keys(cx);
    menu::bind_keys(cx);
}

/// Delay before showing "loading" for a pending listing, so fast folders don't flash blank.
const LOADING_DELAY: Duration = Duration::from_millis(150);
/// Up to this many items, filter inline on the UI thread (microseconds) to avoid an extra frame of
/// flicker.
const INLINE_FILTER_MAX: usize = 3_000;

/// Button on the error banner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ErrorAction {
    /// Try opening this location again.
    Retry(PathBuf),
    /// Log in to the share containing this location, then open it.
    Login(PathBuf),
    /// Run this file operation again: the items of a failed one that are worth retrying (a
    /// program had them open, say).
    RetryOp(Box<crate::shell::FileOp>),
    /// Open this archive with the app Windows has for it: Arke can't read how it is compressed
    /// (#341).
    OpenDefault(PathBuf),
}

#[derive(Clone)]
pub(crate) struct Services {
    pub(crate) fs: Arc<dyn Fs>,
    pub(crate) shell: Arc<dyn Shell>,
    /// SFTP and WebDAV servers (sign-in, host keys); `fs` and `shell` already route remote
    /// paths there.
    pub(crate) remotes: Arc<arke_remote::Remotes>,
}

pub(crate) enum AppEvent {
    Io(IoEvent),
    Search(SearchResults),
    Places(Vec<Place>),
    /// Refreshed disk capacity: (root, (free, total)).
    DiskSpace(Vec<(PathBuf, (u64, u64))>),
    OpenFailed {
        path: PathBuf,
        error: crate::shell::ShellError,
    },
    ClipboardSet {
        result: Result<u32, crate::shell::ShellError>,
        cut: bool,
        count: usize,
        parent: PathBuf,
        names: std::collections::HashSet<Arc<str>>,
    },
    OpFinished {
        verb: &'static str,
        result: Result<crate::shell::OpOutcome, crate::shell::ShellError>,
        /// Boxed: the follow-up is large and events stay small.
        follow: Box<ops::OpFollowUp>,
    },
    /// Status bar message (Ok) or error (Err), already as display text.
    Notice(Result<String, String>),
    /// Quick Look's text editor wrote its file (`Err` is the user-facing reason).
    TextSaved {
        generation: u64,
        result: Result<(), String>,
    },
    /// A selection past the blocks in memory was read for the clipboard.
    TextCopied {
        generation: u64,
        token: u64,
        text: Option<String>,
    },
    /// Open this folder in Arke (e.g. a shortcut to a folder).
    OpenFolder(PathBuf),
    /// Go to the item's folder and select it ("Open file location" on a shortcut).
    RevealPath(PathBuf),
    /// Progress of the extraction or compression with this progress center id.
    ExtractProgress {
        job: u64,
        progress: arke_core::archive::ExtractProgress,
    },
    /// One subfolder's size finished (None if unreadable).
    FolderSize {
        dir: PathBuf,
        name: Arc<str>,
        bytes: Option<u64>,
    },
    CompressDone {
        job: u64,
        result: Result<arke_core::archive::CompressSummary, arke_core::archive::ArchiveError>,
        name: String,
        dest: PathBuf,
    },
    MergePdfDone {
        job: u64,
        result: Result<arke_core::pdf_merge::MergeSummary, arke_core::pdf_merge::MergeError>,
        name: String,
        dest: PathBuf,
    },
    ExtractDone {
        job: u64,
        result: Result<arke_core::archive::ExtractSummary, arke_core::archive::ArchiveError>,
        folder: Option<String>,
    },
    /// The queued extraction or compression with this id was cancelled before it started.
    ArchiveJobDropped(u64),
    Preview {
        generation: u64,
        data: preview::PreviewData,
    },
    /// A page rendered for the preview pane's page list
    PanePdfPage(preview::RenderedPage),
    /// A sharper window of a zoomed PDF page (Quick Look's deep zoom)
    PdfCrop(preview::RenderedCrop),
    /// A sharper window of a zoomed CAD drawing (Quick Look's deep zoom)
    CadWindow(preview::RenderedCadWindow),
    /// More of a previewed text file: its index, or lines read as they come into view.
    PreviewText {
        generation: u64,
        update: preview::TextUpdate,
    },
    /// Creation time of the previewed item, read when its entry came without one (search hits).
    PreviewCreated {
        generation: u64,
        created: std::time::SystemTime,
    },
    /// A shelf item's details, read off the UI thread so Quick Look can open it without its
    /// folder being listed (`None`: it isn't there any more).
    ShelfLookEntry {
        generation: u64,
        path: PathBuf,
        entry: Option<Box<Entry>>,
    },
    /// High-resolution image for Quick Look's actual-size mode.
    ZoomImage {
        generation: u64,
        image: Option<Arc<gpui::RenderImage>>,
    },
    /// The internal video player for the Quick Look session `generation` started, or why it did not.
    VideoStarted {
        generation: u64,
        path: PathBuf,
        /// The player and the channel its events come on; dropped at once when `generation` is stale.
        player: Result<
            (
                Box<dyn crate::shell::VideoPlayerHandle>,
                flume::Receiver<crate::shell::VideoEvent>,
            ),
            crate::shell::ShellError,
        >,
    },
    /// A listing, change or failure for the column view's parent column (`column` tells it apart
    /// from an earlier parent's).
    ParentIo {
        column: u64,
        event: IoEvent,
    },
    /// Link target column: where these links in the folder listed as `generation` point (`None`
    /// when unreadable).
    LinkTargets {
        generation: Gen,
        found: Vec<(Arc<str>, Option<PathBuf>)>,
    },
    /// Background `evaluate-cells` batch result for plugin columns / badges.
    PluginCells {
        token: arke_plugins::BatchToken,
        outcome: plugin_columns::PluginCellsOutcome,
    },
    /// Path bar: folders for a breadcrumb dropdown or autocomplete.
    PathFolders {
        request: u64,
        dir: PathBuf,
        /// Every folder, hidden ones included; consumers apply the hidden rules.
        folders: Vec<Entry>,
    },
    /// Listing or change for a folder expanded in the Details view tree (`explorer_tree.rs`).
    Tree {
        node: u64,
        rel: Arc<str>,
        event: IoEvent,
    },
    /// Cloud sync states of a folder's items (`explorer_cloud.rs`).
    CloudScan {
        dir: PathBuf,
        version: u64,
        scan: crate::shell::CloudScan,
    },
    /// The shell hints that the items of this folder changed (`explorer_cloud.rs`).
    CloudFolderHint(PathBuf),
    /// Listing the folder shown as `generation` (at `version`) again finished; `changed`: items
    /// came or went.
    CloudRechecked {
        dir: PathBuf,
        generation: Gen,
        version: u64,
        changed: bool,
        /// What the folder holds now, for the log.
        counts: cloud::CloudCounts,
    },
    /// A "Show in folder" caller selected these items of `dir` through the shell's window list
    /// (`win_folder_visit.rs`).
    ShellSelected {
        dir: PathBuf,
        names: Vec<Arc<str>>,
    },
    /// The Windows context menu ("Show more options" and pinned commands).
    ShellMenu(menu::ShellMenuEvent),
}

/// A text box of this pane the keyboard is in (F6, `workspace_sidebar_keys.rs`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TypingIn {
    PathBar,
    Search,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ViewMode {
    /// Details: one row per item.
    #[default]
    Details,
    /// Large icons: grid with thumbnails for images.
    Icons,
    /// Columns: parent | current folder | preview.
    Columns,
}

/// Events handled by the tab strip (`Workspace`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ExplorerEvent {
    OpenInNewTab {
        path: PathBuf,
        activate: bool,
    },
    /// A pinned tab was asked to go to another folder: it stays, and `path` opens in a new tab
    /// with `select` selected there.
    LockedNav {
        path: PathBuf,
        select: Vec<Arc<str>>,
    },
    /// "New folder in…" / "New file in…" on a subfolder of a pinned tab: `dir` opens in a new
    /// tab (or the one already on it), and the item is made there.
    LockedNewItem {
        dir: PathBuf,
        kind: ops::NewItem,
    },
    /// Split or unsplit the current tab.
    ToggleSplit,
    /// This pane was clicked (becomes the active side in dual pane).
    Activated,
    /// Dual pane: switch to the other side.
    FocusOtherPane,
    /// Tab (`true`) or Shift+Tab was pressed where the pane has its own meaning for the key and
    /// has nothing to do with it: the window moves to the next or previous stop.
    StepStop(bool),
    /// A copy or move from this pane finished in `dir`, which this pane isn't showing: the other
    /// side, or another Arke window, selects `names` if it shows `dir` (Alt+C/Alt+M, drags
    /// between the panes or windows).
    Arrived {
        dir: PathBuf,
        names: Vec<Arc<str>>,
    },
    /// Needs a login for this network location (Workspace opens the dialog).
    NetLogin(PathBuf),
    /// Extracting an archive needs its password (Workspace asks, then calls `extract_archive`).
    ArchivePassword(crate::archive_password::PasswordAsk),
    /// Moved to another folder (recorded in Recent).
    /// Arrived at a folder; `stepped` when the history recorded a step back to where it was.
    /// `kind` is how it got there (a history menu jump moves the timeline only once it lands).
    Navigated {
        path: PathBuf,
        stepped: bool,
        kind: NavKind,
    },
    /// Back, forward or a history jump went to a page: the workspace shows it over the tab.
    /// `kind` is how it got there (a history menu jump moves the timeline only once it lands).
    PageShown {
        page: NavPage,
        kind: NavKind,
    },
    /// Back, forward or a history jump went to the folder the page covers: the workspace closes
    /// the page.
    PageHidden {
        kind: NavKind,
    },
    /// Home picked from the path bar's drive menu: the workspace shows the Home page.
    OpenHome,
    /// An operation changed this remote folder (servers send no change notifications; panes
    /// showing it relist).
    RemoteChanged(PathBuf),
    /// Right-click on the empty part of the top bar (window drag area): window menu, owned by
    /// Workspace.
    WindowMenu(gpui::Point<gpui::Pixels>),
    /// "Import Arke settings" on a `.json` (the settings page is owned by Workspace).
    ImportSettings(PathBuf),
    /// Dual pane: turn synchronized browsing on or off for this tab.
    ToggleSync,
    /// Dual pane: compare the two folders, or stop comparing.
    ToggleCompare,
    /// Dual pane: select what the comparison marked, in both panes.
    SelectDifferences,
    /// F2 with nothing to rename in the list while a drive or network place is open: the
    /// workspace renames that place if it can be renamed.
    RenamePlace(PathBuf),
    /// Right-click on a folder of the path bar: the workspace shows the folder's menu, the same
    /// one as in the sidebar (a drive's has its rows and Properties too) (#257).
    FolderMenu {
        path: PathBuf,
        position: gpui::Point<Pixels>,
    },
    /// The user chose the whole-PC scope in a folder pane: the workspace opens (or reuses) the
    /// computer search tab, which searches for `text`; this pane goes back to its folder.
    ComputerSearch {
        text: String,
    },
    /// The whole-PC search page was cycled back to a folder scope (Tab onto "this folder",
    /// Shift+Tab onto "subfolders"): the workspace takes the search, and `text`, back to the
    /// pane that asked, so the scope cycle closes (`workspace.rs`).
    LeaveComputerSearch {
        scope: scope::Scope,
        text: String,
    },
    /// A plugin action picked from the context menu: the workspace asks for its form (when it
    /// declares one), runs it in the background and refreshes `files`' folder afterwards.
    PluginAction {
        plugin_id: String,
        action_id: String,
        files: Vec<PathBuf>,
    },
    /// The batch rename dialog was asked for: these rows, in the order the list shows them. The
    /// workspace opens the dialog (it holds the file system and shell it needs).
    BatchRename {
        items: Vec<arke_core::batch_rename::RenameItem>,
    },
    /// A batch rename is over: the workspace tells the dialog, which closes or stays with what
    /// happened. `failures` are ready to show (one localized line each).
    BatchRenameFinished {
        close_on_done: bool,
        renamed: Vec<(PathBuf, String)>,
        failures: Vec<(PathBuf, String)>,
    },
}

/// Where this `Explorer` sits in its tab. Set by `Workspace` before every render.
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent facts about where the pane sits in its tab"
)]
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PaneInfo {
    /// The tab is split into two panes.
    pub(crate) split: bool,
    /// This is the active side.
    pub(crate) active: bool,
    /// Current folder of the other pane (copy/move destination).
    pub(crate) peer: Option<PathBuf>,
    /// Share of the list area width.
    pub(crate) share: f32,
    /// Split tab: room at the tab's right end taken by the shared preview (both panes get it).
    pub(crate) reserve: Pixels,
    /// Split tab: this pane's box runs on under the shared preview (the rightmost pane).
    pub(crate) trailing: bool,
    /// Split tab: this is the active side and the tab's shared preview shows its item.
    pub(crate) preview_host: Option<SharedPreview>,
    /// Split tab: the other pane has Quick Look open. Its card is a deferred layer over the
    /// whole window, so Ctrl+wheel here belongs to Quick Look's zoom, not to this list.
    pub(crate) peer_quick_look: bool,
    /// Dual pane: synchronized browsing is on for this tab.
    pub(crate) synced: bool,
    /// Dual pane: the folders are being compared.
    pub(crate) comparing: bool,
    /// Dual pane: the sync and compare toggles go in this pane's context bar. They act on the
    /// pair, so a split tab draws them once (the rightmost pane), not once per side.
    pub(crate) pair_toggles: bool,
}

impl Default for PaneInfo {
    fn default() -> Self {
        Self {
            split: false,
            active: true,
            peer: None,
            share: 1.,
            reserve: px(0.),
            trailing: false,
            preview_host: None,
            peer_quick_look: false,
            synced: false,
            comparing: false,
            pair_toggles: false,
        }
    }
}

impl EventEmitter<ExplorerEvent> for Explorer {}

/// A location that failed on first open with nothing to go back to. The list shows an error page
/// and the path bar keeps the path.
pub(crate) struct FailedNav {
    pub(crate) path: PathBuf,
    /// Reason text from the system, e.g. folder not found.
    pub(crate) reason: String,
}

/// What [`Explorer::page_closed`] did to the history.
pub(crate) enum PageClosed {
    /// Nothing: no page, or a folder is opening.
    Nothing,
    /// It stepped back to the folder under the page.
    Undone,
    /// It recorded a step to the folder under the page.
    Stepped,
}

struct PendingNav {
    generation: Gen,
    path: PathBuf,
    kind: NavKind,
    /// Names to select once listed (e.g. "Open file location", or the items another program
    /// asked to show selected).
    select: Vec<Arc<str>>,
    /// Per-folder view state to save or put back when this finishes.
    folder_view: folder_view::PendingView,
    /// Arriving starts the history over (the drive the folder was on is gone).
    fresh: bool,
}

#[derive(Default, Clone, Copy, Debug)]
pub(crate) struct Metrics {
    pub(crate) first_frame: Option<Duration>,
    pub(crate) first_listing: Option<Duration>,
    listing_ready: bool,
    /// What this pane's first frame and listing are logged as, if anything.
    pub(crate) clock: StartClock,
    /// First frame, timed by `clock`.
    pub(crate) clock_first_frame: Option<Duration>,
    /// The listing the first frame waited for. A listing of another one (the window started on
    /// Home, and a folder was opened minutes later) isn't the start's (#343).
    timed_listing: Option<Gen>,
}

/// How a pane's first frame and first full listing are logged. A window hands its timing to the
/// pane it shows in its first frame (`Workspace::render`); every other pane is untimed, since it
/// may first be drawn hours later (a restored tab, a folder under Home).
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StartClock {
    #[default]
    Untimed,
    /// The window the process started with: a cold start, from process start.
    Cold(Instant),
    /// A window the resident process opened when asked: from when the request arrived.
    Request(Instant),
}

impl StartClock {
    /// A new window's: a cold start if it is the window the process started with.
    pub(crate) fn for_window(started_at: Instant) -> Self {
        if claim_cold_start(started_at) {
            Self::Cold(started_at)
        } else {
            Self::Untimed
        }
    }
}

/// When the process started (set by `main`, except for a launch in the background, which opens
/// no window). The window created with exactly this time is the first one; any other window (one
/// a resident Arke opens hours later) would log hours as a "cold start".
static PROCESS_START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

pub(crate) fn mark_process_start(at: Instant) {
    let _ = PROCESS_START.set(at);
}

/// Whether a window created with `started_at` logs the cold-start timings; true at most once.
pub(crate) fn claim_cold_start(started_at: Instant) -> bool {
    static CLAIMED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    PROCESS_START.get() == Some(&started_at)
        && !CLAIMED.swap(true, std::sync::atomic::Ordering::Relaxed)
}

/// Inputs a filter result depends on: directory, content version, sort, query. Any change means
/// recompute.
type FilterKey = (Gen, u64, SortSpec, String);

/// When only folder sizes changed and the list is this small, resort inline (about 10k comparisons,
/// well under 1 ms).
const INLINE_SORT_MAX: usize = 1_000;

/// Returns a sorted copy. When sorting by size, `dir_sizes` supplies folder sizes.
fn sort_entries(
    entries: &[Entry],
    spec: SortSpec,
    dir_sizes: Option<&std::collections::HashMap<Arc<str>, u64>>,
) -> Vec<Entry> {
    match dir_sizes {
        Some(sizes) => spec.sorted_with_dir_sizes(entries, sizes),
        None => resort(entries, spec),
    }
}

/// What a left press on item `ix` of `list` does to `selection`, the same in a folder's list
/// and in search results: Shift selects a range (keeping the rest with Ctrl), Ctrl toggles,
/// a plain press selects only the item. Returns `true` for a plain press inside a
/// multi-selection, which keeps it (it may be dragged) and narrows to the item on release.
fn press_selection(
    selection: &mut Selection,
    list: &[Entry],
    ix: usize,
    m: gpui::Modifiers,
    click_count: usize,
) -> bool {
    let in_selection = list.get(ix).is_some_and(|e| selection.contains(&e.name));
    if m.shift {
        selection.extend_to(list, ix, m.control);
    } else if m.control {
        // Ctrl+double-click opens a folder in a new tab: its second click leaves the item
        // selected, whether the first one selected it or (already selected) unselected it.
        if !is_double_click(click_count) || !in_selection {
            selection.toggle(list, ix);
        }
    } else if in_selection && selection.len() > 1 {
        return true;
    } else {
        selection.select_only(list, ix);
    }
    false
}

/// A sort running in the background: (folder, content version, sort, folder size version, system
/// type name version) it was started with.
type SortJob = (Gen, u64, SortSpec, Option<u64>, Option<u32>);

struct Filtered {
    key: FilterKey,
    entries: Arc<Vec<Entry>>,
}

/// What the pane row decided on this frame that others act on (#474).
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct RowFold {
    /// The pane row's layout on this frame (`None` before the first).
    row: Option<fold::RowLayout>,
    /// The context menu being made was opened from "⋯": it gets what the row folded into it.
    menu_from_more: bool,
}

impl RowFold {
    /// The pane row folded Sort into "⋯".
    #[cfg(test)]
    pub(crate) fn sort_in_more(&self) -> bool {
        self.row.is_some_and(|row| row.sort_folded())
    }

    /// The pane row folded synchronized browsing and compare into "⋯".
    #[cfg(test)]
    pub(crate) fn toggles_in_more(&self) -> bool {
        self.row.is_some_and(|row| row.toggles_folded())
    }

    /// The path bar collapses levels: even with everything else folded it is short of its whole
    /// width. The path bar takes this from the row's layout rather than deciding from its slot
    /// on its own, so the two never disagree.
    pub(crate) fn path_collapses(&self) -> bool {
        self.row.is_some_and(|row| row.collapse)
    }
}

/// Path slot, info and tools widths, the path's whole width, and the layout last logged for the
/// pane row.
type FoldLogged = (f32, f32, f32, f32, fold::RowLayout);

#[allow(
    clippy::struct_excessive_bools,
    reason = "UI flags are independent (editing path, loading, show hidden, ...) and don't fit a state machine"
)]
pub(crate) struct Explorer {
    pub(crate) services: Services,
    events_tx: flume::Sender<AppEvent>,
    dir_service: DirService,
    network_cache: Arc<NetworkCache>,
    search: SearchService,
    pub(crate) model: Option<DirModel>,
    pending: Option<PendingNav>,
    pub(crate) history: History,
    /// The page the workspace shows over this pane (Home, the Recycle Bin), which is where the
    /// pane is as far as the history goes: the folder under it stays loaded. Set when a page
    /// opens or history steps to one, cleared once a folder is opened.
    page: Option<NavPage>,
    /// Back and forward button states set by the workspace when they follow the timeline
    /// across tabs (`workspace_nav.rs`); `None`: this pane's own history.
    pub(crate) global_nav: Option<(bool, bool)>,
    /// The pane is in a pinned tab, which keeps its folder: going anywhere else opens a new tab
    /// instead ([`ExplorerEvent::LockedNav`]), and its own back and forward are off. Set by the
    /// workspace.
    pub(crate) locked: bool,
    pub(crate) sort: SortSpec,
    /// Last seen default sort and view. Tabs still on the old defaults follow when settings change.
    seen_defaults: (SortSpec, ViewMode),
    /// Per-folder view memory as this tab sees it (`explorer_folder_view.rs`).
    folder_view: folder_view::State,
    /// Show extensions; show thumbnails in grid (settings).
    pub(crate) show_extensions: bool,
    /// Folders' localized names in this listing (#370).
    pub(crate) localized: localized_names::LocalizedNames,
    /// Checkboxes next to items (settings).
    pub(crate) show_checkboxes: bool,
    /// Column widths were dragged but not saved yet (saved on release).
    pub(crate) column_resized: bool,
    /// Pressed on a header divider (a Details column's, or the search results' Location): which
    /// column, where (x), and its width then.
    column_drag: Option<(details::ResizeTarget, Pixels, Pixels)>,
    /// The preview pane's edge was dragged (or reset) but the width is not saved yet.
    pub(crate) preview_resized: bool,
    /// Pressed on the preview pane's edge: where (x), and the pane's width then (until released).
    preview_drag_start: Option<(Pixels, Pixels)>,
    /// A column view column was dragged but its width is not saved yet (saved on release).
    pub(crate) view_column_resized: Option<crate::prefs::ViewColumn>,
    /// Pressed on a column view divider: which column, where (x), and the column's width then
    /// (until released).
    view_column_drag: Option<(crate::prefs::ViewColumn, Pixels, Pixels)>,
    /// Where the symlinks and junctions in this folder point (Link target column).
    link_targets: details::LinkTargets,
    /// Plugin-contributed Details columns, badges, cell cache and async batches.
    plugin_columns: plugin_columns::PluginColumns,
    /// 生命周期钩子观察状态：上次渲染的目录与选区签名（变化时异步投递事件）。
    pub(crate) plugin_hooks: crate::plugin_hooks::ExplorerHookState,
    /// Alt-drop with the menu still open: files to drop and destination.
    pub(crate) pending_drop: Option<(Vec<PathBuf>, PathBuf)>,
    /// Right button down on an item, not yet a drag (see `explorer_dnd.rs`).
    pub(crate) right_press: Option<dnd::RightPress>,
    /// Group details view by sort column (settings), plus the computed sections.
    pub(crate) group_rows: bool,
    group_cache: groups::GroupCache,
    /// Labels of the collapsed sections of the folder on show (#287); not saved.
    collapsed_groups: std::collections::HashSet<SharedString>,
    pub(crate) show_thumbnails: bool,
    /// Read images and exe icons on network locations too (settings, off by default).
    pub(crate) network_thumbnails: bool,
    /// Names given to mapped drives and network places (settings), shown for their roots.
    pub(crate) place_names: crate::place_names::Names,
    /// Language currently used for input placeholders.
    language: crate::settings::Language,
    sort_inflight: Option<SortJob>,
    /// Version of the system type names the current order was sorted with (`None`: the sort
    /// doesn't use the Type column). Names arrive after the first sort.
    type_order: Option<u32>,
    /// Folder size version the current order was sorted with (dir, content version, size version).
    /// `None` if sizes weren't used.
    size_order: Option<(Gen, u64, u64)>,
    show_hidden: bool,
    /// Extensions the user previews as plain text (settings, as typed there).
    custom_text_extensions: String,
    /// Hidden-rules version the list was built with.
    hidden_rules: u32,
    hidden_count: usize,
    pub(crate) selection: Selection,
    /// Cursor index in the displayed list (cache of `selection.cursor()`).
    pub(crate) cursor: Option<usize>,
    /// Scroll to the cursor once it resolves (a folder opened with an item to select, an operation
    /// that names its result), and how.
    scroll_to_cursor: Option<ScrollStrategy>,
    scroll: UniformListScrollHandle,
    list_focus: FocusHandle,
    path_input: Entity<TextInput>,
    pub(crate) editing_path: bool,
    /// What the path bar's box held when editing began: Tab completes only once it differs.
    path_entry: String,
    /// Marquee selection in progress.
    marquee: Option<marquee::Marquee>,
    /// The left press landed on an item, so the list's own handler doesn't start a marquee.
    row_pressed: bool,
    list_bounds: marquee::ListBounds,
    /// Folder dropdown opened from a breadcrumb chevron or the overflow button.
    path_popup: Option<path_bar::PathPopup>,
    /// The folder dropdown a press outside it just closed.
    path_popup_dismissed: Option<path_bar::Dismissed>,
    /// Autocomplete while typing a path.
    suggest: path_bar::Suggest,
    path_bounds: path_bar::PathBounds,
    /// Width of the title bar slot the path bar fills.
    path_slot: path_bar::SlotWidth,
    /// Width of the pane row's item count or selection actions (last frame). With
    /// [`Self::path_slot`] it is the room the path bar and the selection share (#388).
    info_slot: path_bar::SlotWidth,
    /// Width of the pane row's view tools that fold ("⋯", Sort, the view switcher or button) on
    /// the last frame: part of the room the row shares out (#474).
    tools_slot: path_bar::SlotWidth,
    /// Width of what of the folder's info never folds (paste, new folder, the comparison's chip)
    /// on the last frame: the item count beside it hides when the row is short (#474).
    rest_slot: path_bar::SlotWidth,
    /// What the pane row's layout was last logged with (`arke::fold` at debug level, #528).
    fold_logged: std::cell::Cell<Option<FoldLogged>>,
    /// Where the pane row's folded Sort went (#474).
    pub(crate) row_fold: RowFold,
    /// The title row's search box width and the press-to-drag on the path bar.
    top_row: top_bar::TopRow,
    /// The pane row's buttons from the keyboard (F6).
    toolbar: toolbar::ToolbarKeys,
    /// The keyboard in the row's flyouts, Sort and View options.
    flyout: toolbar::FlyoutKeys,
    filter_input: Entity<TextInput>,
    /// Filter box text, excluding uncommitted IME composition.
    pub(crate) query: String,
    filtered: Option<Filtered>,
    filter_inflight: Option<FilterKey>,
    filter_task: Option<Task<()>>,
    /// Content search (`content:`) running over this folder's files.
    content_filter: Option<filters::ContentFilter>,
    /// 目录插件过滤器：缓存的贡献点、缓存时的插件修订号、已激活的芯片键。
    plugin_filters: Vec<crate::plugins::PluginFilterContribution>,
    plugin_filters_revision: Option<u64>,
    pub(crate) active_plugin_filters: std::collections::BTreeSet<String>,
    /// 正在展示的插件过滤器结果与后台求值状态。
    plugin_filter_results: Option<filters::PluginFiltered>,
    plugin_filter_inflight: Option<filters::PluginFilterKey>,
    plugin_filter_task: Option<Task<()>>,
    plugin_filter_cancel: Option<Arc<AtomicBool>>,
    plugin_filter_serial: u64,
    /// Filter whose menu is open in the search panel.
    filter_menu: Option<Facet>,
    /// Highlighted row of that menu.
    menu_cursor: usize,
    /// Whether that row is lit: only once a key moved it or the menu was opened with the keys.
    /// Opened with the mouse, the row under the pointer is the only one lit.
    menu_keys: bool,
    /// Keyboard focus inside the search panel (Tab from the box). Mouse use keeps focus in the
    /// box so typing goes on there.
    panel_focus: FocusHandle,
    /// Keyboard position in the search panel.
    panel_cursor: scope::PanelItem,
    /// Where the panel and its filter buttons were drawn (to place a filter's menu).
    panel_geometry: std::rc::Rc<std::cell::RefCell<filters::PanelGeometry>>,
    /// Esc closed the panel; it stays closed until the box is focused again or Tab.
    panel_dismissed: bool,
    /// Filter box is in subfolder search mode.
    pub(crate) search_mode: bool,
    /// Root and include-hidden flag of the running walk. If neither changes, only the query is
    /// updated.
    search_root: Option<(PathBuf, bool)>,
    /// "Search in this folder": the subfolder search walks this folder (below the one shown)
    /// instead of the folder shown. Cleared when search mode ends.
    search_in: Option<PathBuf>,
    pub(crate) search_results: Option<SearchResults>,
    /// The order a header click chose for the results (#55); `None` keeps the relevance order.
    /// Ends with search mode.
    pub(crate) search_sort: Option<arke_core::SearchSort>,
    /// The hits of `search_results` in relevance order, kept while `search_sort` reorders them
    /// (a click back to relevance doesn't search again).
    search_relevance: Option<Arc<Vec<Arc<arke_core::SearchHit>>>>,
    /// Deleted or moved away since the walk started: the walk doesn't watch for changes, so
    /// hits at or below these are left out of every result until the next fresh walk.
    search_gone: Vec<PathBuf>,
    pub(crate) search_cursor: Option<usize>,
    /// What is selected in the search results (#413), with the list's own [`Selection`].
    pub(crate) search_pick: search_select::SearchPick,
    /// "Similar results" (#396) were opened for this query text; another text closes them.
    similar_open: Option<String>,
    /// Nothing in the subfolders matched this query text as typed, so the walk lists similar
    /// names instead (#396).
    similar_fallback: Option<String>,
    /// The keyboard cursor is on the "Similar results" row (`search_cursor` is then `None`: the
    /// row isn't a hit).
    similar_focus: bool,
    /// Search scope is the whole PC (`search_mode` is also true; results come from the index).
    search_global: bool,
    /// 插件搜索提供者：串行号（丢弃过期结果）、后台任务、取消标记、当前命中与是否前缀触发。
    plugin_search_serial: u64,
    plugin_search_task: Option<Task<()>>,
    plugin_search_cancel: Option<Arc<AtomicBool>>,
    pub(crate) plugin_search_hits: Vec<crate::plugin_search::PluginSearchHit>,
    pub(crate) plugin_search_prefix: bool,
    /// This pane is the window's computer search tab ("整機搜尋"): it searches the whole PC; its
    /// scope row's folder scopes hand the search back to the pane that asked
    /// ([`Explorer::request_scope`]). The workspace makes it, finds it (`is_computer_page`) and
    /// activates it.
    computer_page: bool,
    /// Whole-PC query: serial (stale results are dropped), background task, index size at the
    /// last query, and what Everything was doing then (it has no item count to watch).
    global_serial: u64,
    global_task: Option<Task<()>>,
    global_count: Option<usize>,
    global_everything_revision: u32,
    global_watch: Option<Subscription>,
    /// The scope strip collapses once typing starts so it doesn't cover the list. Tab or the scope
    /// chip reopens it.
    scope_strip_open: bool,
    search_scroll: UniformListScrollHandle,
    typeahead: TypeAhead,
    pending_typeahead: Option<PendingTypeAhead>,
    pub(crate) view_mode: ViewMode,
    /// Icon size of the Icons view (`explorer_icons.rs`), remembered per folder with the view.
    pub(crate) icon_size: IconSize,
    /// The grid's column count is about to change (new icon size or view): scroll the cursor back
    /// into view once the new count is known.
    recenter_grid: bool,
    /// Ctrl+wheel movement not yet worth a whole step (touchpads send small amounts).
    zoom_accum: f32,
    /// The view options flyout is open (`explorer_viewopts.rs`).
    view_options_open: bool,
    /// The view options flyout was just closed and is fading out.
    pub(crate) closing_view_options: Option<crate::motion::Leaving<()>>,
    /// The sort flyout is open (`explorer_sortopts.rs`).
    sort_options_open: bool,
    /// The sort flyout was just closed and is fading out.
    pub(crate) closing_sort_options: Option<crate::motion::Leaving<()>>,
    /// Its icon size slider is being dragged.
    icon_slider_drag: std::rc::Rc<std::cell::Cell<bool>>,
    /// Display scale at the last render, for thumbnail decode sizes.
    ui_scale: f32,
    /// Details view tree: expanded folders and their listings (`explorer_tree.rs`).
    tree: tree::Tree,
    /// Current grid column count, computed from the width during render.
    pub(crate) grid_cols: usize,
    pub(crate) media: Entity<MediaStore>,
    /// Parent window (HWND) for file operation dialogs.
    owner: Option<isize>,
    pub(crate) renaming: Option<ops::Renaming>,
    pub(crate) context_menu: Option<menu::ContextMenu>,
    /// The menu for a right press on an item, made on the press so the Windows menu is read
    /// while the button is still down; shown on release (#278).
    pub(crate) early_menu: Option<menu::EarlyMenu>,
    /// A dismissed context menu fading out (drawn inert, see `motion::Leaving`).
    pub(crate) closing_menu: Option<crate::motion::Leaving<menu::ContextMenu>>,
    /// This tab's extractions and compressions, in line (#407): the first runs, the others wait
    /// for it.
    pub(crate) extract_jobs: Vec<menu::ExtractJob>,
    /// This tab's place in the archive queue (`op_queue::enter_archive`), unique in the process.
    pub(crate) archive_line: u64,
    /// After creating a folder, start renaming it once it shows up in the list (`true`: whole name
    /// selected, see [`ops::NewItem::File`]).
    rename_when_appears: Option<(Arc<str>, bool)>,
    /// A finished compression's archive or merge's PDF: renamed once it is listed, unless the user
    /// is typing somewhere else by then (#409).
    rename_after_new_file: Option<Arc<str>>,
    /// "New folder…" / "New file…" on a folder item, waiting for that folder's listing.
    pending_create: Option<ops::PendingCreate>,
    /// After delete, wait for the items to disappear, then select the item at the old position.
    pending_reselect: Option<(Vec<Arc<str>>, usize)>,
    /// The only selected item, taken out of the list by a change (an editor's save that deletes the
    /// file first) and when: if it comes back under the name soon, it is selected again (#434).
    vanished_selection: Option<(Arc<str>, Instant)>,
    pub(crate) ops_running: usize,
    /// Progress of the running file operation (drawn by Arke) and which operation it is.
    pub(crate) op_progress: Option<(Arc<crate::shell::OpProgress>, &'static str)>,
    /// Progress center dropdown in the top bar is open.
    pub(crate) ops_open: bool,
    /// It was just dismissed and is fading out (see `motion::Leaving`).
    pub(crate) closing_ops: Option<crate::motion::Leaving<()>>,
    /// Status bar message, e.g. "Copied 3 items".
    pub(crate) notice: Option<String>,
    /// Notice counting down to auto-dismiss.
    notice_timer: Option<(String, Task<()>)>,
    /// The notice toast drawn last frame (text, offers Undo), to notice it going away.
    notice_shown: Option<(String, bool)>,
    /// A notice toast that just went away, fading out.
    pub(crate) closing_notice: Option<crate::motion::Leaving<(String, bool)>>,
    /// Undo offered on the notice: the notice text it belongs to and the undo id. Ignored once
    /// the notice shows something else.
    pub(crate) notice_undo: Option<(String, u64)>,
    /// Another action offered on the notice (e.g. the sidebar's Undo for a removed favorite):
    /// ignored once the notice shows something else.
    pub(crate) notice_action: Option<NoticeAction>,
    pub(crate) places: Vec<Place>,
    pub(crate) pane: PaneInfo,
    /// Dual pane folder compare: how this pane's items differ from the other side's, by name.
    /// Dropped on navigation.
    pub(crate) compare: Option<Arc<std::collections::HashMap<Arc<str>, arke_core::compare::Mark>>>,
    /// Press inside a multi-selection: keep the selection (it may be dragged) and narrow to this
    /// item on release if no drag happened.
    click_select: Option<usize>,
    /// What the last single-click-mode click opened: the item and the folder it was in. A later
    /// click of the same quick run that lands on the same item in the same folder must not open
    /// it again (a file would launch twice; a folder that did not navigate is not worth a retry).
    /// A folder that did navigate never matches: the folder differs.
    last_click_open: Option<(PathBuf, Option<PathBuf>)>,
    /// An Alt+click just opened Properties (single-click mode); its double-click must not open a
    /// second window (#493).
    alt_props_opened: bool,
    /// The last press landed on this item's name (set by the name, read by the item's handler,
    /// which runs after it).
    name_pressed: Option<usize>,
    /// A press on the name of the only selected item (#89): released without a second click, it
    /// renames once the double-click time has passed, like Explorer.
    rename_press: Option<Arc<str>>,
    rename_wait: Option<Task<()>>,
    /// Single-click mode, point to select: the item the pointer rests on (row, name) and the
    /// timer that selects it when the system hover time has passed (#46).
    hover_pick: Option<(usize, Arc<str>, Task<()>)>,
    /// List density (settings, shared by all tabs).
    pub(crate) density: Density,
    /// Preview pane on the right is open (settings).
    pub(crate) preview_pane: bool,
    /// Whether the video and PDF preview plugins are enabled (settings): the preview and the
    /// player read this instead of the store, and `on_settings_changed` reloads the preview when
    /// either changes.
    preview_plugins: (bool, bool),
    /// The preview pane was just turned on: it slides in (only then, not on every redraw).
    pub(crate) preview_cue: crate::motion::Cue,
    /// The user just picked another layout: the list brightens in.
    pub(crate) view_cue: crate::motion::Cue,
    /// Space-bar Quick Look is open.
    pub(crate) quick_look: bool,
    /// Quick Look showing a shelf item instead of the list's cursor (a shelf item's double
    /// click): this tab keeps the folder it shows, and ↑/↓ step through the shelf's files.
    pub(crate) look_shelf: Option<preview::ShelfLook>,
    /// Bumped by every shelf item Quick Look was asked for: an item whose details arrive after
    /// another one was asked for (or after the card closed) is dropped.
    pub(crate) look_shelf_gen: u64,
    /// A name committed from Quick Look's title, still to be listed: the card stays up while the
    /// folder is between listings, and follows the item again once it appears.
    pub(crate) look_rename_pending: Option<Arc<str>>,
    /// Quick Look was just dismissed and is fading out (see `motion::Leaving`).
    pub(crate) closing_quick_look: Option<crate::motion::Leaving<()>>,
    /// Open confirmation dialog (before delete, extension change).
    pub(crate) confirm: Option<confirm::Confirm>,
    /// A cancelled confirmation fading out.
    pub(crate) closing_confirm: Option<crate::motion::Leaving<confirm::Confirm>>,
    /// Items a recycle left because they are too big for the Recycle Bin, waiting to be asked
    /// about (the dialog needs a Window; asked during render, once no other dialog is open).
    pub(crate) too_big_ask: Option<(Vec<PathBuf>, ops::OpFollowUp)>,
    /// The batch rename dialog's rows, while its two operations (here, then on servers) run.
    pub(crate) batch_pending: Option<ops::BatchRenamePending>,
    /// Subfolder sizes, computed in the background.
    folder_sizes: sizes::FolderSizes,
    pub(crate) preview: Option<preview::Preview>,
    /// Left column of the column view (parent folder).
    parent_column: Option<columns::ParentColumn>,
    pub(crate) preview_gen: u64,
    /// Quick Look's PDF find bar while it is open (`explorer_preview.rs`).
    pub(crate) pdf_find: Option<preview::PdfFind>,
    /// The Quick Look video player (`explorer_preview.rs`): its generation and running session.
    pub(crate) video_gen: u64,
    pub(crate) video_session: Option<preview::VideoSession>,
    /// Quick Look's playback choices for this window: loop the file, and open the next video when
    /// one ends. Kept across videos (like the speed), not in the settings file.
    pub(crate) video_loop: bool,
    pub(crate) video_autoplay_next: bool,
    /// The video seek bar is dragged; where to seek to when it is let go.
    pub(crate) video_seek_drag: std::rc::Rc<std::cell::Cell<bool>>,
    pub(crate) video_seek_target: std::rc::Rc<std::cell::Cell<Option<u64>>>,
    /// When the drag last sent a seek to the player: the picture follows the thumb in samples,
    /// since every seek flushes the decoder.
    pub(crate) video_seek_sent: std::rc::Rc<std::cell::Cell<Option<std::time::Instant>>>,
    /// A sampled seek is waiting for its picture (its target, in ms): the next one is held back
    /// until a frame lands on it (or [`preview::SEEK_SETTLE`] passes), so seeks never queue up on
    /// a slow decoder.
    pub(crate) video_seek_sample: std::rc::Rc<std::cell::Cell<Option<u64>>>,
    /// The spot the bar (and a repeated arrow key) was last asked to show, and when. The
    /// player's reports carry the sampled position, which lags a seek in flight; this keeps the
    /// bar on the ask until a picture lands there (or [`preview::SEEK_TARGET_HOLD`] passes).
    pub(crate) video_seek_ask: std::rc::Rc<std::cell::Cell<Option<(u64, std::time::Instant)>>>,
    /// A repeated arrow's newest target, not sent yet: only the last one matters.
    pub(crate) video_key_seek_pending: std::rc::Rc<std::cell::Cell<Option<u64>>>,
    /// The last arrow seek still inside its sample window (its target, and when it went out).
    pub(crate) video_key_seek_inflight:
        std::rc::Rc<std::cell::Cell<Option<(u64, std::time::Instant)>>>,
    /// When the last arrow seek was sent. The minimum interval is paced by this, not by a
    /// picture landing: a fast backward seek can land between two key repeats, and letting that
    /// reopen the gate would put the command rate back at the keyboard's.
    pub(crate) video_key_seek_at: std::rc::Rc<std::cell::Cell<Option<std::time::Instant>>>,
    /// The trailing send for a repeated arrow's last target; replaced by each coalesced press.
    pub(crate) video_key_seek_flush: Option<Task<()>>,
    /// A stage growth waiting for the window to stop resizing before the video is opened again
    /// at the new box; every viewport change replaces it.
    pub(crate) video_resize_task: Option<Task<()>>,
    /// The volume bar is dragged.
    pub(crate) video_volume_drag: std::rc::Rc<std::cell::Cell<bool>>,
    /// Quick Look's card mode: the normal card, the theater card (the window) or fullscreen.
    pub(crate) look_mode: preview::LookMode,
    /// A fullscreen window to leave once Quick Look's ghost is done fading (the close path that
    /// started it had no window).
    pub(crate) look_exit_pending: bool,
    /// A click on the video's picture, waiting to see whether a second one makes it a double
    /// click (the theater mode).
    pub(crate) video_click: Option<Task<()>>,
    /// Quick Look's video controls: shown or fading, and where they were dragged to.
    pub(crate) video_controls: preview::ControlsState,
    /// Quick Look's picture menu (right-click on an image: copy the picture), while it is open.
    pub(crate) image_menu: Option<preview::ImageCopyMenu>,
    preview_task: Option<Task<()>>,
    /// 插件预览调用（WASM）的取消令牌：切换文件时置位，旧任务在下个 epoch 被中断。
    plugin_preview_cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// Quick Look actual-size mode.
    pub(crate) zoom: preview::Zoom,
    /// Recently rendered PDF pages, so paging back and moving between files is instant.
    pdf_cache: preview::PdfCache,
    /// Window size and scale factor at the last render (PDF pages render in device pixels).
    screen: (gpui::Size<Pixels>, f32),
    /// Cloud sync states of the current folder (`explorer_cloud.rs`).
    pub(crate) cloud: cloud::CloudStates,
    /// Pane width at the last render; decides whether columns and the filter box collapse.
    pane_width: Pixels,
    /// Whether and how wide the preview pane fits at the last render's width.
    fit: layout::Fit,
    /// Details (or search results) column geometry at the last render; `None` in the grid and
    /// the column view.
    cols: Option<layout::Columns>,
    /// Sideways scroll the header was drawn at in this render (`None`: no header), to redraw it
    /// if the list clamps its own.
    header_x: std::rc::Rc<std::cell::Cell<Option<Pixels>>>,
    /// Height the side preview's frame got at the last layout (less than asked for in a short
    /// window), so a PDF's pages fit what is shown.
    pane_frame_h: std::rc::Rc<std::cell::Cell<Option<Pixels>>>,
    /// Where the side preview's content frame and column were drawn, and the drag of the boundary
    /// between the frame and the details below it.
    pane_split: std::rc::Rc<std::cell::Cell<preview::PaneSplit>>,
    /// The side preview's details, which scroll (with a scrollbar) in a window too short for them.
    pane_info_scroll: (gpui::ScrollHandle, crate::scrollbar::ScrollbarDrag),
    /// Full pane width including the preview pane. The top bar and context bar span it, so it
    /// decides which buttons collapse.
    pub(crate) bar_width: Pixels,
    /// The paper's box: [`Self::bar_width`] without a split tab's shared preview, which the
    /// rightmost pane's top bar spans but its paper doesn't.
    paper_width: Pixels,
    pub(crate) show_loading: bool,
    pub(crate) error: Option<String>,
    /// Failed on first open: the list shows an error page instead of a toast.
    pub(crate) failed: Option<FailedNav>,
    /// Scrollbar drag state.
    pub(crate) scrollbar_drag: crate::scrollbar::ScrollbarDrag,
    /// The same for the sideways scrollbar under Details columns wider than the pane.
    pub(crate) hscrollbar_drag: crate::scrollbar::ScrollbarDrag,
    /// Scroll position and scrollbar for scrollable content in the preview pane and Quick Look
    /// (text, folders, archives).
    pub(crate) preview_scroll: gpui::ScrollHandle,
    /// Where the progress ring is drawn now (eases toward the real progress), and its next frame.
    pub(crate) ring: std::rc::Rc<op_view::RingState>,
    pub(crate) preview_scrollbar: crate::scrollbar::ScrollbarDrag,
    /// Sideways scrollbars of the same two, for previews wider than their frame (sheets, CSV).
    pub(crate) preview_hscrollbar: crate::scrollbar::ScrollbarDrag,
    pub(crate) look_scroll: gpui::ScrollHandle,
    pub(crate) look_scrollbar: crate::scrollbar::ScrollbarDrag,
    pub(crate) look_hscrollbar: crate::scrollbar::ScrollbarDrag,
    /// Quick Look Markdown rich editor: the page laid out from the buffer for the current
    /// revision/width, and where its canvas was drawn.
    pub(crate) look_rich: std::cell::RefCell<Option<std::rc::Rc<crate::explorer::rich::Layout>>>,
    pub(crate) look_rich_bounds:
        std::rc::Rc<std::cell::RefCell<Option<gpui::Bounds<gpui::Pixels>>>>,
    /// Quick Look text: the selection or the caret, and the anchor a drag started from.
    pub(crate) look_text_sel: Option<crate::explorer::preview::TextSel>,
    pub(crate) look_text_drag: Option<crate::explorer::preview::TextSel>,
    /// Quick Look text: the find bar, when open.
    pub(crate) text_find: Option<crate::explorer::preview::TextFind>,
    /// Quick Look text: editing the whole file in place.
    pub(crate) look_text_edit: bool,
    /// Quick Look text: a save is being written.
    pub(crate) look_text_saving: bool,
    /// Quick Look text: which past-the-blocks selection read the clipboard should take.
    pub(crate) look_text_copy: u64,
    /// Quick Look text: the IME composition's range, in the whole text's UTF-16 units.
    pub(crate) text_marked: Option<std::ops::Range<usize>>,
    /// Error banner button (server unreachable: retry; login needed: log in).
    pub(crate) error_action: Option<ErrorAction>,
    /// Showing the last cached contents of a network folder (fresh listing pending, or the server
    /// is unreachable).
    pub(crate) showing_cached: bool,
    /// Terminal outcome for the current request, independent of dismissible error toasts.
    listing_failure: Option<FailKind>,
    /// Changes on every navigation; auto-retry only reopens if the user hasn't gone elsewhere.
    retry_token: u64,
    last_timing: Option<ListTiming>,
    started_at: Instant,
    pub(crate) metrics: Metrics,
    bench: Option<Bench>,
    loading_task: Option<Task<()>>,
    sort_task: Option<Task<()>>,
    /// Watcher changes too many for the UI thread in a large folder, merged in the background
    delta_merge: Option<DeltaMerge>,
    _event_loop: Task<()>,
    _subscriptions: Vec<Subscription>,
}

/// Path for messages: only the last two components (`…\Projects\Reports`), since a full path crowds
/// out the reason.
pub(crate) fn short_path(path: &Path) -> String {
    let parts: Vec<_> = path.components().collect();
    if parts.len() <= 3 {
        return path.display().to_string();
    }
    let tail: PathBuf = parts[parts.len() - 2..].iter().collect();
    format!("…{}{}", std::path::MAIN_SEPARATOR, tail.display())
}

/// Unresolved input owned synchronously, so cancellation cannot race a delayed retry task.
struct PendingTypeAhead {
    generation: Gen,
    path: PathBuf,
    matching: TypeAhead,
    anchor: Option<Arc<str>>,
}

/// Watcher changes being merged in the background ([`Explorer::merge_in_background`]).
struct DeltaMerge {
    generation: Gen,
    /// Changes that arrived since, applied after the merge.
    backlog: Vec<arke_core::Delta>,
    _task: Task<()>,
}

/// A button on the notice toast that isn't a file operation's Undo: the notice text it belongs
/// to, its label and what it does.
pub(crate) struct NoticeAction {
    pub(crate) text: String,
    pub(crate) label: SharedString,
    pub(crate) run: std::rc::Rc<dyn Fn(&mut App)>,
}

pub(crate) fn spawn_thread(name: &str, f: impl FnOnce() + Send + 'static) {
    if let Err(err) = std::thread::Builder::new().name(name.into()).spawn(f) {
        log::error!("failed to spawn thread {name}: {err}");
    }
}

/// Most folders the back and forward buttons' menu lists.
pub(crate) const HISTORY_MENU_MAX: usize = 15;

/// How long a pinned tab waits to learn whether a path typed in it is a file before opening it
/// in a new tab anyway.
const LOCKED_PROBE_WAIT: Duration = Duration::from_millis(500);

impl Explorer {
    pub(crate) fn new(
        services: Services,
        start_path: PathBuf,
        bench: Option<Bench>,
        started_at: Instant,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new_cached(
            services,
            start_path,
            bench,
            started_at,
            crate::network_cache::shared(),
            window,
            cx,
        )
    }

    /// A construction-local store, installed before any navigation, with no global test override.
    #[cfg(test)]
    pub(crate) fn new_with_network_cache(
        services: Services,
        start_path: PathBuf,
        cache: Arc<NetworkCache>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new_cached(
            services,
            start_path,
            None,
            Instant::now(),
            cache,
            window,
            cx,
        )
    }

    #[allow(
        clippy::too_many_lines,
        reason = "Many fields, each needing an initial value; splitting this up would read worse"
    )]
    fn new_cached(
        services: Services,
        start_path: PathBuf,
        bench: Option<Bench>,
        started_at: Instant,
        network_cache: Arc<NetworkCache>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (events_tx, dir_service, search, event_loop) =
            Self::start_services(&services, Arc::clone(&network_cache), cx);

        let path_input = cx.new(|cx| TextInput::new(t!("path.placeholder").to_string(), cx));
        let input_focus = path_input.read(cx).focus_handle(cx);
        let filter_input = cx.new(|cx| TextInput::new(t!("filter.placeholder").to_string(), cx));
        // Thumbnail and system icon cache is shared app-wide; repaint when new images load.
        let media = MediaStore::global(&services, cx);
        let settings = SettingsStore::global(cx);
        let folder_views = crate::folder_views::FolderViewStore::global(cx);
        let subscriptions = vec![
            cx.observe(&media, |_, _, cx| cx.notify()),
            cx.observe(&settings, Self::on_settings_changed),
            cx.observe(&folder_views, Self::on_folder_views_changed),
            // Progress center changes (start, finish, periodic poll): repaint the top bar ring and
            // overlay.
            cx.observe_global::<crate::op_center::OpCenter>(|_, cx| cx.notify()),
            cx.subscribe_in(&path_input, window, Self::on_path_event),
            cx.on_blur(&input_focus, window, |this, _window, cx| {
                if this.editing_path {
                    this.editing_path = false;
                    this.clear_suggestions();
                    cx.notify();
                }
            }),
            cx.subscribe_in(&filter_input, window, Self::on_filter_event),
            cx.on_focus(
                &filter_input.read(cx).focus_handle(cx),
                window,
                |this, _, _| {
                    this.cancel_typeahead();
                },
            ),
            cx.on_focus(&input_focus, window, |this, _, _| this.cancel_typeahead()),
            // Quick Look closes on the way out unless the user asked it to stay
            // (`keep_quick_look_on_blur`, on by default): switching to another window leaves it
            // open, over the list, until Esc or Space closes it. A video that's playing goes on
            // playing in the background, and its Quick Look stays for it either way.
            cx.observe_window_activation(window, |this, window, cx| {
                if !window.is_window_active()
                    && !this.quick_look_is_playing_video()
                    && !this.video_subtitle_picker_active()
                    && !SettingsStore::global(cx)
                        .read(cx)
                        .settings
                        .keep_quick_look_on_blur
                {
                    this.close_quick_look(cx);
                }
            }),
        ];

        let list_focus = cx.focus_handle();
        window.focus(&list_focus, cx);
        let grid_bench = bench
            .as_ref()
            .is_some_and(|b| b.mode() == crate::bench::BenchMode::ScrollGrid);
        let defaults = {
            let s = &settings.read(cx).settings;
            (s.default_sort(), s.default_view)
        };

        let mut this = Self {
            services,
            events_tx,
            dir_service,
            network_cache,
            search,
            model: None,
            pending: None,
            history: History::default(),
            page: None,
            global_nav: None,
            locked: false,
            sort: defaults.0,
            seen_defaults: defaults,
            // A benchmark measures a fixed view, never one saved by the user
            folder_view: folder_view::State::new(
                settings.read(cx).settings.remember_folder_views && bench.is_none(),
                folder_views.read(cx),
            ),
            show_extensions: settings.read(cx).settings.show_extensions,
            localized: localized_names::LocalizedNames::default(),
            show_checkboxes: settings.read(cx).settings.show_checkboxes,
            column_resized: false,
            column_drag: None,
            preview_resized: false,
            preview_drag_start: None,
            view_column_resized: None,
            view_column_drag: None,
            link_targets: details::LinkTargets::default(),
            plugin_columns: plugin_columns::PluginColumns::default(),
            plugin_hooks: crate::plugin_hooks::ExplorerHookState::default(),
            pending_drop: None,
            right_press: None,
            group_rows: settings.read(cx).settings.group_rows,
            group_cache: groups::GroupCache::default(),
            collapsed_groups: std::collections::HashSet::new(),
            show_thumbnails: settings.read(cx).settings.show_thumbnails,
            network_thumbnails: settings.read(cx).settings.network_thumbnails,
            place_names: settings.read(cx).settings.place_names.clone(),
            language: crate::settings::Language::System,
            sort_inflight: None,
            type_order: None,
            size_order: None,
            show_hidden: settings.read(cx).settings.show_hidden,
            custom_text_extensions: settings.read(cx).settings.custom_text_extensions.clone(),
            hidden_rules: arke_core::entry::hidden_rules_version(),
            hidden_count: 0,
            selection: Selection::default(),
            cursor: None,
            scroll_to_cursor: None,
            scroll: UniformListScrollHandle::new(),
            list_focus,
            path_input,
            editing_path: false,
            path_entry: String::new(),
            marquee: None,
            row_pressed: false,
            list_bounds: marquee::ListBounds::default(),
            path_popup: None,
            path_popup_dismissed: None,
            suggest: path_bar::Suggest::default(),
            path_bounds: path_bar::PathBounds::default(),
            path_slot: path_bar::SlotWidth::default(),
            info_slot: path_bar::SlotWidth::default(),
            tools_slot: path_bar::SlotWidth::default(),
            rest_slot: path_bar::SlotWidth::default(),
            fold_logged: std::cell::Cell::new(None),
            row_fold: RowFold::default(),
            top_row: top_bar::TopRow::default(),
            toolbar: toolbar::ToolbarKeys::new(cx.focus_handle()),
            flyout: toolbar::FlyoutKeys::new(cx.focus_handle()),
            filter_input,
            query: String::new(),
            filtered: None,
            filter_inflight: None,
            filter_task: None,
            content_filter: None,
            plugin_filters: Vec::new(),
            plugin_filters_revision: None,
            active_plugin_filters: std::collections::BTreeSet::new(),
            plugin_filter_results: None,
            plugin_filter_inflight: None,
            plugin_filter_task: None,
            plugin_filter_cancel: None,
            plugin_filter_serial: 0,
            filter_menu: None,
            menu_cursor: 0,
            menu_keys: false,
            panel_focus: cx.focus_handle(),
            panel_cursor: scope::PanelItem::Scope(scope::Scope::Here),
            panel_geometry: std::rc::Rc::default(),
            panel_dismissed: false,
            search_mode: false,
            search_root: None,
            search_in: None,
            search_results: None,
            search_sort: None,
            search_relevance: None,
            search_gone: Vec::new(),
            search_cursor: None,
            search_pick: search_select::SearchPick::default(),
            similar_open: None,
            similar_fallback: None,
            similar_focus: false,
            search_global: false,
            plugin_search_serial: 0,
            plugin_search_task: None,
            plugin_search_cancel: None,
            plugin_search_hits: Vec::new(),
            plugin_search_prefix: false,
            computer_page: false,
            global_serial: 0,
            global_task: None,
            global_count: None,
            global_everything_revision: 0,
            global_watch: None,
            scope_strip_open: false,
            search_scroll: UniformListScrollHandle::new(),
            typeahead: TypeAhead::default(),
            pending_typeahead: None,
            // The grid scroll benchmark starts in large icons.
            view_mode: if grid_bench {
                ViewMode::Icons
            } else {
                defaults.1
            },
            icon_size: IconSize::default(),
            recenter_grid: false,
            zoom_accum: 0.,
            view_options_open: false,
            closing_view_options: None,
            sort_options_open: false,
            closing_sort_options: None,
            icon_slider_drag: std::rc::Rc::default(),
            ui_scale: 1.,
            tree: tree::Tree::new(settings.read(cx).settings.details_tree),
            grid_cols: 1,
            media,
            owner: Self::owner_from(window),
            renaming: None,
            context_menu: None,
            early_menu: None,
            closing_menu: None,
            extract_jobs: Vec::new(),
            archive_line: menu::next_archive_line(),
            rename_when_appears: None,
            rename_after_new_file: None,
            pending_create: None,
            pending_reselect: None,
            vanished_selection: None,
            ops_running: 0,
            op_progress: None,
            ops_open: false,
            closing_ops: None,
            notice: None,
            notice_timer: None,
            notice_shown: None,
            closing_notice: None,
            notice_undo: None,
            notice_action: None,
            places: Vec::new(),
            pane: PaneInfo::default(),
            compare: None,
            click_select: None,
            last_click_open: None,
            alt_props_opened: false,
            name_pressed: None,
            rename_press: None,
            rename_wait: None,
            hover_pick: None,
            density: settings.read(cx).settings.density,
            preview_pane: settings.read(cx).settings.preview_pane,
            preview_plugins: {
                let read = settings.read(cx);
                let st = &read.settings;
                (
                    crate::plugins::enabled(crate::plugins::PluginId::VideoPreview, st),
                    crate::plugins::enabled(crate::plugins::PluginId::PdfPreview, st),
                )
            },
            preview_cue: crate::motion::Cue::default(),
            view_cue: crate::motion::Cue::default(),
            quick_look: false,
            look_shelf: None,
            look_shelf_gen: 0,
            look_rename_pending: None,
            closing_quick_look: None,
            confirm: None,
            closing_confirm: None,
            too_big_ask: None,
            batch_pending: None,
            folder_sizes: sizes::FolderSizes::default(),
            preview: None,
            parent_column: None,
            preview_gen: 0,
            pdf_find: None,
            video_gen: 0,
            video_session: None,
            video_loop: false,
            video_autoplay_next: false,
            video_seek_drag: std::rc::Rc::default(),
            video_seek_target: std::rc::Rc::default(),
            video_seek_sent: std::rc::Rc::default(),
            video_seek_sample: std::rc::Rc::default(),
            video_seek_ask: std::rc::Rc::default(),
            video_key_seek_pending: std::rc::Rc::default(),
            video_key_seek_inflight: std::rc::Rc::default(),
            video_key_seek_at: std::rc::Rc::default(),
            video_key_seek_flush: None,
            video_resize_task: None,
            video_volume_drag: std::rc::Rc::default(),
            look_mode: preview::LookMode::default(),
            look_exit_pending: false,
            video_click: None,
            video_controls: preview::ControlsState::default(),
            image_menu: None,
            zoom: preview::Zoom::default(),
            pdf_cache: preview::PdfCache,
            screen: (
                gpui::size(
                    crate::theme::scaled_px(1280.),
                    crate::theme::scaled_px(800.),
                ),
                1.,
            ),
            cloud: cloud::CloudStates::default(),
            preview_task: None,
            plugin_preview_cancel: None,
            pane_width: crate::theme::scaled_px(1000.),
            fit: layout::Fit::default(),
            cols: None,
            header_x: std::rc::Rc::default(),
            pane_frame_h: std::rc::Rc::default(),
            pane_split: std::rc::Rc::default(),
            pane_info_scroll: Default::default(),
            bar_width: crate::theme::scaled_px(1000.),
            paper_width: crate::theme::scaled_px(1000.),
            show_loading: false,
            error: None,
            failed: None,
            scrollbar_drag: crate::scrollbar::ScrollbarDrag::default(),
            hscrollbar_drag: crate::scrollbar::ScrollbarDrag::default(),
            preview_scroll: gpui::ScrollHandle::new(),
            ring: std::rc::Rc::default(),
            preview_scrollbar: crate::scrollbar::ScrollbarDrag::default(),
            preview_hscrollbar: crate::scrollbar::ScrollbarDrag::default(),
            look_scroll: gpui::ScrollHandle::new(),
            look_scrollbar: crate::scrollbar::ScrollbarDrag::default(),
            look_hscrollbar: crate::scrollbar::ScrollbarDrag::default(),
            look_rich: std::cell::RefCell::new(None),
            look_rich_bounds: std::rc::Rc::new(std::cell::RefCell::new(None)),
            look_text_sel: None,
            look_text_drag: None,
            text_find: None,
            look_text_edit: false,
            look_text_saving: false,
            look_text_copy: 0,
            text_marked: None,
            error_action: None,
            showing_cached: false,
            listing_failure: None,
            retry_token: 0,
            last_timing: None,
            started_at,
            metrics: Metrics::default(),
            bench,
            loading_task: None,
            sort_task: None,
            delta_merge: None,
            _event_loop: event_loop,
            _subscriptions: subscriptions,
        };
        this.navigate(start_path, NavKind::New, cx);
        this
    }

    /// Starts background services and the foreground task that receives their results.
    fn start_services(
        services: &Services,
        network_cache: Arc<NetworkCache>,
        cx: &mut Context<Self>,
    ) -> (flume::Sender<AppEvent>, DirService, SearchService, Task<()>) {
        let (events_tx, events_rx) = flume::unbounded::<AppEvent>();
        let io_tx = events_tx.clone();
        let mut dir_service = DirService::new(
            Arc::clone(&services.fs),
            Arc::new(move |event| {
                let _ = io_tx.send(AppEvent::Io(event));
            }),
        )
        .with_cache(network_cache);
        if let Some(probe) = services.shell.net_probe() {
            dir_service = dir_service.with_probe(probe);
        }
        let search_tx = events_tx.clone();
        // Below a network location in "this PC" search, its index stands in for walking the share.
        let search = SearchService::with_index(
            Arc::clone(&services.fs),
            Arc::new(move |results| {
                let _ = search_tx.send(AppEvent::Search(results));
            }),
            Some(Arc::new(crate::global_search::indexed_tree)),
        );
        // Background results are handled in order on this foreground task; awaiting doesn't block
        // the UI thread.
        let event_loop = cx.spawn(async move |this, cx| {
            while let Ok(event) = events_rx.recv_async().await {
                if this
                    .update(cx, |this, cx| this.handle_event(event, cx))
                    .is_err()
                {
                    break;
                }
            }
        });

        {
            let shell = Arc::clone(&services.shell);
            let tx = events_tx.clone();
            spawn_thread("places", move || {
                let _ = tx.send(AppEvent::Places(shell.load_places()));
            });
        }

        (events_tx, dir_service, search, event_loop)
    }

    // ───────────────────────── Navigation ─────────────────────────

    /// Path to show right now: the target while navigating, so feedback is immediate.
    pub(crate) fn display_path(&self) -> Option<&Path> {
        self.pending
            .as_ref()
            .map(|p| p.path.as_path())
            .or_else(|| self.model.as_ref().map(|m| m.path.as_path()))
            .or_else(|| self.failed.as_ref().map(|f| f.path.as_path()))
    }

    pub(crate) fn current_path(&self) -> Option<&Path> {
        self.model.as_ref().map(|m| m.path.as_path())
    }

    /// Relists if this folder is shown (after another pane changed it on a server).
    pub(crate) fn reload_if_showing(&mut self, path: &Path, cx: &mut Context<Self>) {
        if self.current_path() == Some(path) {
            self.reload(cx);
        }
    }

    /// Shows a transient notice toast at the bottom of the pane.
    pub(crate) fn show_notice(&mut self, text: String, cx: &mut Context<Self>) {
        self.notice = Some(text);
        cx.notify();
    }

    /// The folder shown is on an SFTP or WebDAV server.
    pub(crate) fn on_remote(&self) -> bool {
        self.display_path()
            .is_some_and(arke_core::remote::is_remote)
    }

    /// Tab title: the folder name (`C:\` for drive roots, the share name for `\server\share`), or the
    /// name given to a mapped drive or network place. The computer search tab names the search.
    pub(crate) fn tab_title(&self) -> SharedString {
        if self.computer_page {
            return t!("tab.computer_search").to_string().into();
        }
        match self.display_path() {
            Some(p) => crate::place_names::shown_name(&self.place_names, p)
                .unwrap_or_else(|| tab_title_for(p))
                .into(),
            None => crate::brand::NAME.into(),
        }
    }

    /// This pane is the computer search tab ("整機搜尋"): it starts on the whole-PC scope, and
    /// its folder scopes hand the search back to the pane that asked.
    pub(crate) const fn is_computer_page(&self) -> bool {
        self.computer_page
    }

    /// Sends a navigation request and returns immediately. The switch happens when the first result
    /// arrives.
    pub(crate) fn navigate(&mut self, path: PathBuf, kind: NavKind, cx: &mut Context<Self>) {
        self.navigate_selecting(path, kind, None, cx);
    }

    pub(crate) fn navigate_selecting(
        &mut self,
        path: PathBuf,
        kind: NavKind,
        select: Option<Arc<str>>,
        cx: &mut Context<Self>,
    ) {
        self.navigate_selecting_all(path, kind, select.into_iter().collect(), cx);
    }

    /// Like [`Self::navigate`], selecting every name in `select` once the folder is listed.
    pub(crate) fn navigate_selecting_all(
        &mut self,
        path: PathBuf,
        kind: NavKind,
        select: Vec<Arc<str>>,
        cx: &mut Context<Self>,
    ) {
        self.cancel_typeahead();
        // Remote URLs in one spelling (`Path::join` adds backslashes), so history and the
        // sidebar compare them right.
        let path = arke_core::remote::canonical(path);
        // A pinned tab keeps its folder (QTTabBar's locked tabs): somewhere else opens beside it.
        if kind != NavKind::Refresh && self.locked_elsewhere(&path) {
            cx.emit(ExplorerEvent::LockedNav { path, select });
            return;
        }
        self.go_to(path, kind, select, cx);
    }

    /// The pane keeps its folder and `path` is another one.
    fn locked_elsewhere(&self, path: &Path) -> bool {
        self.keeps_folder()
            && self
                .display_path()
                .is_some_and(|here| !same_folder(here, path))
    }

    /// The pane is pinned and has a folder to keep. One whose folder can't be shown (renamed,
    /// deleted, a drive or server gone: the error page) can be pointed somewhere else in place.
    pub(crate) const fn keeps_folder(&self) -> bool {
        self.locked && !(self.failed.is_some() || (self.model.is_none() && self.pending.is_none()))
    }

    /// A path typed in a pinned tab's path bar opens beside it. A file isn't a folder to open a
    /// tab on: it opens, and its folder shows it selected, in this tab when that is the pinned
    /// folder. Whether it is a file is asked off the UI thread; a slow answer (a sleeping server)
    /// leaves it to the new tab, which handles files itself.
    fn locked_nav(&mut self, path: PathBuf, select: Vec<Arc<str>>, cx: &mut Context<Self>) {
        let path = arke_core::remote::canonical(path);
        if arke_core::remote::is_remote(&path) || path.file_name().is_none() {
            cx.emit(ExplorerEvent::LockedNav { path, select });
            return;
        }
        let fs = Arc::clone(&self.services.fs);
        let probe = path.clone();
        let (tx, rx) = flume::bounded(1);
        spawn_thread("locked-nav-probe", move || {
            let (stat_tx, stat_rx) = flume::bounded(1);
            spawn_thread("locked-nav-stat", move || {
                let _ = stat_tx.send(fs.stat(&probe).is_ok_and(|e| !e.is_dir_like()));
            });
            let _ = tx.send(stat_rx.recv_timeout(LOCKED_PROBE_WAIT).unwrap_or(false));
        });
        cx.spawn(async move |this, cx| {
            let is_file = rx.recv_async().await.unwrap_or(false);
            let _ = this.update(cx, |this, cx| {
                this.finish_locked_nav(path, select, is_file, cx);
            });
        })
        .detach();
    }

    fn finish_locked_nav(
        &mut self,
        path: PathBuf,
        select: Vec<Arc<str>>,
        is_file: bool,
        cx: &mut Context<Self>,
    ) {
        let file = is_file
            .then(|| Some((arke_core::path::parent(&path)?, path.file_name()?)))
            .flatten();
        let Some((parent, name)) = file else {
            cx.emit(ExplorerEvent::LockedNav { path, select });
            return;
        };
        let name: Arc<str> = name.to_string_lossy().into();
        self.open_file(path.clone(), cx);
        if self
            .display_path()
            .is_some_and(|here| same_folder(here, &parent))
        {
            self.select_in_folder(&parent, vec![name], cx);
        } else {
            cx.emit(ExplorerEvent::LockedNav {
                path: parent,
                select: vec![name],
            });
        }
    }

    /// [`Self::navigate`] even in a pinned tab: for moves the tab can't refuse, such as leaving a
    /// drive that is being ejected.
    pub(crate) fn navigate_unlocked(
        &mut self,
        path: PathBuf,
        kind: NavKind,
        cx: &mut Context<Self>,
    ) {
        let path = arke_core::remote::canonical(path);
        self.go_to(path, kind, Vec::new(), cx);
    }

    fn go_to(
        &mut self,
        path: PathBuf,
        kind: NavKind,
        select: Vec<Arc<str>>,
        cx: &mut Context<Self>,
    ) {
        self.cancel_typeahead();
        self.listing_failure = None;
        // A network location was opened, so the NAS is awake and global search can refresh its
        // index.
        crate::global_search::GlobalSearch::wake(&path, cx);
        // Before the request: the listing is sorted the way the target folder is shown.
        let folder_view = self.folder_view_on_navigate(&path, kind, cx);
        let generation = self.dir_service.navigate(
            path.clone(),
            ListOptions {
                sort: self.list_sort(),
                show_hidden: self.show_hidden,
                watch: true,
            },
        );
        self.retry_token += 1;
        if kind != NavKind::Refresh {
            // Navigated away via the sidebar or a path bar dropdown: drop the path input.
            self.editing_path = false;
            self.clear_suggestions();
            self.error = None;
            self.failed = None;
            self.error_action = None;
            self.notice = None;
            self.renaming = None;
            self.rename_when_appears = None;
            self.rename_after_new_file = None;
            self.look_rename_pending = None;
            self.pending_create = None;
            self.pending_reselect = None;
            // Filter and search belong to the old folder, and so does a folder comparison. A
            // folder opened from the computer search page makes this a normal folder tab again.
            self.computer_page = false;
            self.reset_filter(cx);
            self.compare = None;
            self.reset_collapsed_groups();

            // So does Quick Look: left open, it would pop up again over the new folder.
            self.close_quick_look(cx);
        }
        self.pending = Some(PendingNav {
            generation,
            path,
            kind,
            select,
            folder_view,
            fresh: false,
        });
        self.loading_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(LOADING_DELAY).await;
            let _ = this.update(cx, |this, cx| {
                if this
                    .pending
                    .as_ref()
                    .is_some_and(|p| p.generation == generation && p.kind != NavKind::Refresh)
                {
                    this.show_loading = true;
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    /// Error banner button: retry, or log in with credentials and then open.
    pub(crate) fn run_error_action(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(action) = self.error_action.take() else {
            return;
        };
        self.error = None;
        match action {
            ErrorAction::Retry(path) => self.retry(path, cx),
            ErrorAction::RetryOp(op) => self.retry_op(*op, cx),
            ErrorAction::OpenDefault(path) => self.open_file(path, cx),
            ErrorAction::Login(path) => {
                // Arke's own dialog (opened by Workspace) asks for credentials and reopens this tab
                // on success.
                // Keep the message and button so they can be used again after a cancel or failure.
                let _ = window;
                self.error = Some(t!("error.login_failed", name = path.display()).into_owned());
                self.error_action = Some(ErrorAction::Login(path.clone()));
                cx.emit(ExplorerEvent::NetLogin(path));
            }
        }
        cx.notify();
    }

    /// Opens again (refreshes if it's the same location, without adding a history entry).
    fn retry(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.error = None;
        self.error_action = None;
        let kind = if self.current_path() == Some(path.as_path()) {
            NavKind::Refresh
        } else {
            NavKind::New
        };
        self.navigate(path, kind, cx);
    }

    /// While the server is unreachable, probe in the background with backoff (5, 10, 20, 30 s, up
    /// to
    /// 10 min). Reopens automatically if the server is back and the user hasn't navigated away.
    /// Only probes; doesn't relist or repeat the error.
    fn schedule_auto_retry(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        // SFTP and WebDAV servers aren't probed; Retry is one click.
        if arke_core::remote::is_remote(&path) {
            return;
        }
        let Some(probe) = self.services.shell.net_probe() else {
            return;
        };
        let token = self.retry_token;
        cx.spawn(async move |this, cx| {
            let started = std::time::Instant::now();
            let mut delay = Duration::from_secs(5);
            while started.elapsed() < Duration::from_mins(10) {
                cx.background_executor().timer(delay).await;
                delay = (delay * 2).min(Duration::from_secs(30));
                let waiting = this
                    .update(cx, |this, _| {
                        this.retry_token == token
                            && this.error_action == Some(ErrorAction::Retry(path.clone()))
                    })
                    .unwrap_or(false);
                if !waiting {
                    return;
                }
                let (tx, rx) = flume::bounded(1);
                let probe = Arc::clone(&probe);
                let target = path.clone();
                spawn_thread("net-retry-probe", move || {
                    let up = probe
                        .unc(&target)
                        .and_then(|unc| arke_core::net::server_of(&unc))
                        .is_some_and(|server| probe.reach(&server) == arke_core::net::Reach::Up);
                    let _ = tx.send(up);
                });
                if rx.recv_async().await.unwrap_or(false) {
                    let _ = this.update(cx, |this, cx| {
                        if this.retry_token == token
                            && this.error_action == Some(ErrorAction::Retry(path.clone()))
                        {
                            log::info!("server is back, reopening {}", path.display());
                            this.retry(path.clone(), cx);
                        }
                    });
                    return;
                }
            }
        })
        .detach();
    }

    /// On returning to Arke, recheck network folders since SMB change notifications are sometimes
    /// missed. No-op for local folders.
    pub(crate) fn recheck_network(&self) {
        self.dir_service.recheck();
    }

    /// Whether the path is inside a cloud-synced folder such as OneDrive: a sync root listed in the
    /// sidebar, or one found by asking the Cloud Files API about a folder opened in this tab.
    pub(crate) fn in_cloud(&self, path: &Path) -> bool {
        self.places
            .iter()
            .any(|p| matches!(p.kind, crate::shell::PlaceKind::Cloud) && path.starts_with(&p.path))
            || self.cloud.detected(path)
    }

    /// Refreshes sidebar disk capacity (after delete or copy, on returning to Arke, after emptying
    /// the
    /// recycle bin). Only drives with capacity bars (local fixed and removable); never network
    /// drives.
    pub(crate) fn refresh_disk_space(&self) {
        let roots: Vec<PathBuf> = self
            .places
            .iter()
            .filter(|p| {
                matches!(
                    p.kind,
                    crate::shell::PlaceKind::Drive {
                        remote: false,
                        space: Some(_)
                    }
                )
            })
            .map(|p| p.path.clone())
            .collect();
        if roots.is_empty() {
            return;
        }
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        spawn_thread("disk-space", move || {
            let _ = tx.send(AppEvent::DiskSpace(shell.disk_spaces(&roots)));
        });
    }

    pub(crate) fn reload_places(&self) {
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        spawn_thread("places", move || {
            let _ = tx.send(AppEvent::Places(shell.load_places()));
        });
    }

    /// State for the sidebar nav buttons: (can go back, can go forward, can refresh).
    pub(crate) const fn nav_state(&self) -> (bool, bool, bool) {
        (self.can_go(true), self.can_go(false), self.model.is_some())
    }

    /// Whether this pane's own history can go back (or forward). Never in a pinned tab: its
    /// folder stays, and back from a tab opened out of it returns to it across tabs.
    pub(crate) const fn can_go(&self, back: bool) -> bool {
        !self.locked
            && if back {
                self.history.can_go_back()
            } else {
                self.history.can_go_forward()
            }
    }

    pub(crate) fn go_back(&mut self, _: &GoBack, _: &mut Window, cx: &mut Context<Self>) {
        self.cancel_typeahead();
        if !self.locked {
            self.step_history(NavKind::Back, cx);
        }
    }

    /// The drive this pane was on is gone: opens `home` with nothing of the old folder left, no
    /// way back to it in the history.
    pub(crate) fn leave_removed_drive(&mut self, home: PathBuf, cx: &mut Context<Self>) {
        self.navigate_unlocked(home, NavKind::New, cx);
        if let Some(pending) = self.pending.as_mut() {
            pending.fresh = true;
        }
    }

    pub(crate) fn go_forward(&mut self, _: &GoForward, _: &mut Window, cx: &mut Context<Self>) {
        self.cancel_typeahead();
        if !self.locked {
            self.step_history(NavKind::Forward, cx);
        }
    }

    /// The location a Back, Forward or Jump goes to, if the history has it.
    fn history_target(&self, kind: NavKind) -> Option<&Location> {
        match kind {
            NavKind::Back => self.history.back_target(),
            NavKind::Forward => self.history.forward_target(),
            NavKind::Jump { back: true, steps } => self.history.back_at(steps),
            NavKind::Jump { back: false, steps } => self.history.forward_at(steps),
            NavKind::New | NavKind::Refresh => None,
        }
    }

    /// Goes to the location `kind` names (Back, Forward or a Jump). A folder is navigated to
    /// and enters the history once it is listed; a page opens over the pane at once, and so does
    /// the folder under the page that is shown again (nothing to list). Returns whether it went.
    fn step_history(&mut self, kind: NavKind, cx: &mut Context<Self>) -> bool {
        let Some(target) = self.history_target(kind).cloned() else {
            return false;
        };
        match target {
            Location::Folder(path) => {
                // The folder under the page is already shown, or still opening for the first
                // time (a tab restored on Home): nothing to list, the page just goes.
                let settled = self.model.is_none()
                    || self
                        .pending
                        .as_ref()
                        .is_none_or(|p| p.kind == NavKind::Refresh);
                let under = settled
                    && self.page.is_some()
                    && self.display_path().is_some_and(|p| same_folder(p, &path));
                if under {
                    let from = self.page.take().map(Location::Page);
                    self.history.commit(kind, from, &Location::Folder(path));
                    cx.emit(ExplorerEvent::PageHidden { kind });
                    cx.notify();
                } else {
                    self.navigate(path, kind, cx);
                }
            }
            Location::Page(page) => {
                let from = self.here();
                self.history.commit(kind, from, &Location::Page(page));
                self.page = Some(page);
                cx.emit(ExplorerEvent::PageShown { page, kind });
                cx.notify();
            }
        }
        true
    }

    /// Where the pane is for the history: the page over it, else its folder (`None` before the
    /// first folder is listed).
    fn here(&self) -> Option<Location> {
        self.current_path().map(|path| {
            self.page
                .map_or_else(|| Location::Folder(path.to_path_buf()), Location::Page)
        })
    }

    /// The workspace opened `page` over this pane. The folder (or page) it covers goes into the
    /// history like any location left behind; `start` says the page is where the tab starts, so
    /// there is nothing before it. Returns whether the history recorded a step.
    pub(crate) fn enter_page(&mut self, page: NavPage, start: bool) -> bool {
        if self.page == Some(page) {
            return false;
        }
        // The folder still opening counts: a tab restored on Home has not listed it yet.
        let from = self.display_path().map(|path| {
            self.page
                .map_or_else(|| Location::Folder(path.to_path_buf()), Location::Page)
        });
        self.page = Some(page);
        if start {
            self.history = History::default();
            return false;
        }
        let stepped = from.is_some();
        self.history
            .commit(NavKind::New, from, &Location::Page(page));
        stepped
    }

    /// The workspace shows no page over this pane now, though the pane is on one: it was closed
    /// (the Home button again, Esc, another page), so the folder under it is where the pane is.
    /// When that folder is what Back would open, closing the page is Back (Forward opens the page
    /// again); otherwise it is a step to the folder, as if opened from the page. Waits while a
    /// folder is opening, which takes the place of the page.
    pub(crate) fn page_closed(&mut self) -> PageClosed {
        if self
            .pending
            .as_ref()
            .is_some_and(|p| p.kind != NavKind::Refresh)
        {
            return PageClosed::Nothing;
        }
        let Some(path) = self.current_path().map(Path::to_path_buf) else {
            return PageClosed::Nothing;
        };
        let Some(page) = self.page.take() else {
            return PageClosed::Nothing;
        };
        let folder = Location::Folder(path);
        let kind = if self.history.back_target() == Some(&folder) {
            NavKind::Back
        } else {
            NavKind::New
        };
        self.history
            .commit(kind, Some(Location::Page(page)), &folder);
        if kind == NavKind::Back {
            PageClosed::Undone
        } else {
            PageClosed::Stepped
        }
    }

    /// Puts the pane on `page` without touching the history (a tab moved here with its history
    /// and its Home page).
    pub(crate) const fn set_page(&mut self, page: Option<NavPage>) {
        self.page = page;
    }

    /// The page the pane is on, as far as the history goes.
    pub(crate) const fn page(&self) -> Option<NavPage> {
        self.page
    }

    /// Locations the back (or forward) button's menu lists, the nearest first. None in a pinned
    /// tab, whose buttons are off too.
    pub(crate) fn history_menu(&self, back: bool) -> Vec<Location> {
        self.history_list(back, HISTORY_MENU_MAX)
    }

    /// The location the back (or forward) button goes to: the top row of its menu.
    pub(crate) fn history_next(&self, back: bool) -> Option<Location> {
        self.history_list(back, 1).into_iter().next()
    }

    /// The first `limit` locations of [`Self::history_menu`].
    fn history_list(&self, back: bool, limit: usize) -> Vec<Location> {
        if self.locked {
            return Vec::new();
        }
        let entries: Box<dyn Iterator<Item = &Location>> = if back {
            Box::new(self.history.back_entries())
        } else {
            Box::new(self.history.forward_entries())
        };
        entries.take(limit).cloned().collect()
    }

    /// How far down the back (or forward) history `target` is now: `steps` if it is still there,
    /// else the nearest place it moved to (the history changed while a menu listing it was
    /// open), or `None` if it is no longer on that side.
    pub(crate) fn history_steps_to(
        &self,
        back: bool,
        steps: usize,
        target: &Location,
    ) -> Option<usize> {
        let at = |steps| {
            if back {
                self.history.back_at(steps)
            } else {
                self.history.forward_at(steps)
            }
        };
        if at(steps) == Some(target) {
            return Some(steps);
        }
        let mut entries: Box<dyn Iterator<Item = &Location>> = if back {
            Box::new(self.history.back_entries())
        } else {
            Box::new(self.history.forward_entries())
        };
        entries.position(|l| l == target).map(|ix| ix + 1)
    }

    /// Opens the `steps`-th location of the back (or forward) history (1 is what the button
    /// opens), leaving the ones passed over on the other side. Returns whether it started going
    /// there.
    pub(crate) fn go_to_history(
        &mut self,
        back: bool,
        steps: usize,
        cx: &mut Context<Self>,
    ) -> bool {
        !self.locked && steps != 0 && self.step_history(NavKind::Jump { back, steps }, cx)
    }

    pub(crate) fn go_up(&mut self, _: &GoUp, _: &mut Window, cx: &mut Context<Self>) {
        // Editing Quick Look's text: Backspace deletes, it doesn't leave the folder.
        if self.text_backspace(false, cx) {
            return;
        }
        self.cancel_typeahead();
        let Some(here) = self.display_path().map(Path::to_path_buf) else {
            return;
        };
        if let Some(parent) = arke_core::path::parent(&here) {
            // From a share root (`\\server\docs`) up to the server: select the share.
            let came_from = arke_core::path::leaf_name(&here).map(Arc::from);
            self.navigate_selecting(parent, NavKind::New, came_from, cx);
        }
    }

    pub(crate) fn refresh(&mut self, _: &Refresh, _: &mut Window, cx: &mut Context<Self>) {
        self.cancel_typeahead();
        self.folder_sizes.invalidate();
        self.reload(cx);
        self.parent_relist();
        if self.search_mode {
            // Refresh also rewalks subfolders.
            self.search_root = None;
            self.update_search(cx);
        }
    }

    /// Selects these names when the navigation in flight finishes (a window opened for a folder
    /// with items to show selected).
    pub(crate) fn select_on_arrival(&mut self, names: Vec<Arc<str>>) {
        self.cancel_typeahead();
        if let Some(pending) = &mut self.pending {
            pending.select = names;
        }
    }

    /// Selects `names` when this view shows (or is loading) `folder` ("Show in folder" arrives
    /// after the folder was opened). Returns whether it was this view's folder.
    pub(crate) fn select_in_folder(
        &mut self,
        folder: &Path,
        names: Vec<Arc<str>>,
        cx: &mut Context<Self>,
    ) -> bool {
        let same = |a: &Path| {
            arke_core::takeover::within(a, folder) && arke_core::takeover::within(folder, a)
        };
        if let Some(pending) = &self.pending {
            if !same(&pending.path) {
                return false;
            }
            self.select_on_arrival(names);
            return true;
        }
        if !self.current_path().is_some_and(same) {
            return false;
        }
        self.cancel_typeahead();
        if names.is_empty() {
            return false;
        }
        let first = Arc::clone(&names[0]);
        self.selection = Selection::default();
        self.selection.select_names(names);
        self.selection.set_cursor_name(Some(first));
        self.cursor = None;
        self.scroll_to_cursor = Some(ScrollStrategy::Center);
        // The folder is already listed, so nothing else will place the cursor: do it now, which
        // also scrolls the item to the middle.
        self.resolve_cursor();
        cx.notify();
        true
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        // Explicit actions cancel before reload; only automatic same-target rescans retain intent.
        let intent = self.pending_typeahead.take();
        let typing = self.typeahead.clone();
        // Navigation in flight: resend it (e.g. when toggling hidden files) instead of refreshing
        // the old folder.
        if let Some((path, kind, select)) = self
            .pending
            .as_ref()
            .map(|p| (p.path.clone(), p.kind, p.select.clone()))
        {
            self.navigate_selecting_all(path, kind, select, cx);
        } else if let Some(path) = self.current_path().map(Path::to_path_buf) {
            self.navigate(path, NavKind::Refresh, cx);
            self.tree_relist();
        }
        if let Some(mut intent) = intent
            && self.display_path() == Some(intent.path.as_path())
        {
            intent.generation = self.dir_service.current_gen();
            self.pending_typeahead = Some(intent);
            self.typeahead = typing;
        }
    }

    /// Ctrl+H: changes the setting for all tabs (`on_settings_changed` relists).
    fn toggle_hidden(&mut self, _: &ToggleHidden, _: &mut Window, cx: &mut Context<Self>) {
        let show = !self.show_hidden;
        SettingsStore::global(cx).update(cx, |s, cx| s.update(|st| st.show_hidden = show, cx));
    }

    // ───────────────────────── Background events ─────────────────────────

    #[allow(clippy::too_many_lines, reason = "one short arm per background event")]
    fn handle_event(&mut self, event: AppEvent, cx: &mut Context<Self>) {
        match event {
            AppEvent::Places(places) => {
                // The first places of a window: Quick Access pins from File Explorer (#45).
                crate::quick_access::refresh(&self.services.shell, places.clone(), cx);
                self.places = places;
                self.folder_view_on_places(cx);
                cx.notify();
            }
            AppEvent::DiskSpace(spaces) => {
                let mut changed = false;
                for place in &mut self.places {
                    if let crate::shell::PlaceKind::Drive { space, .. } = &mut place.kind
                        && let Some((_, now)) = spaces.iter().find(|(root, _)| *root == place.path)
                        && *space != Some(*now)
                    {
                        *space = Some(*now);
                        changed = true;
                    }
                }
                if changed {
                    cx.notify();
                }
            }
            AppEvent::OpenFailed { path, error } => {
                let name = path.file_name().unwrap_or(path.as_os_str());
                self.error = Some(
                    t!(
                        "error.open_failed",
                        name = name.to_string_lossy(),
                        error = error
                    )
                    .into_owned(),
                );
                cx.notify();
            }
            AppEvent::OpenFolder(path) => self.navigate(path, NavKind::New, cx),
            AppEvent::RevealPath(path) => match (path.parent(), path.file_name()) {
                (Some(parent), Some(name)) => self.navigate_selecting(
                    parent.to_path_buf(),
                    NavKind::New,
                    Some(name.to_string_lossy().into()),
                    cx,
                ),
                // Drive root: open it directly.
                _ => self.navigate(path, NavKind::New, cx),
            },
            AppEvent::Io(event) => self.handle_io(event, cx),
            AppEvent::CloudScan { dir, version, scan } => {
                self.handle_cloud_scan(dir, version, scan, cx);
            }
            AppEvent::CloudFolderHint(dir) => self.cloud_folder_hint(&dir),
            AppEvent::CloudRechecked {
                dir,
                generation,
                version,
                changed,
                counts,
            } => {
                let recheck = cloud::Rechecked {
                    generation,
                    version,
                    changed,
                    counts,
                };
                self.cloud_rechecked(&dir, recheck, cx);
            }
            AppEvent::ShellSelected { dir, names } => {
                self.select_in_folder(&dir, names, cx);
            }
            AppEvent::Search(results) => self.handle_search(results, cx),
            AppEvent::ClipboardSet {
                result,
                cut,
                count,
                parent,
                names,
            } => self.handle_clipboard_set(result, cut, count, parent, names, cx),
            AppEvent::OpFinished {
                verb,
                result,
                follow,
            } => self.handle_op_finished(verb, result, *follow, cx),
            AppEvent::Notice(Ok(msg)) => {
                self.notice = Some(msg);
                cx.notify();
            }
            AppEvent::Notice(Err(msg)) => {
                self.error = Some(msg);
                cx.notify();
            }
            AppEvent::ExtractProgress { job, progress } => {
                self.handle_extract_progress(job, progress, cx);
            }
            AppEvent::FolderSize { dir, name, bytes } => {
                self.handle_folder_size(&dir, name, bytes, cx);
            }
            AppEvent::CompressDone {
                job,
                result,
                name,
                dest,
            } => {
                self.handle_compress_done(job, result, name, dest, cx);
            }
            AppEvent::MergePdfDone {
                job,
                result,
                name,
                dest,
            } => {
                self.handle_merge_done(job, result, name, dest, cx);
            }
            AppEvent::ExtractDone {
                job,
                result,
                folder,
            } => {
                self.handle_extract_done(job, result, folder, cx);
            }
            AppEvent::ArchiveJobDropped(job) => self.handle_archive_job_dropped(job, cx),
            AppEvent::Preview { generation, data } => self.handle_preview(generation, data, cx),
            AppEvent::PanePdfPage(page) => self.handle_pane_pdf_page(page, cx),
            AppEvent::PdfCrop(crop) => self.handle_pdf_crop(crop, cx),
            AppEvent::CadWindow(window) => self.handle_cad_window(window, cx),
            AppEvent::PreviewText { generation, update } => {
                self.handle_preview_text(generation, update, cx);
            }
            AppEvent::TextSaved { generation, result } => {
                self.handle_text_saved(generation, result, cx);
            }
            AppEvent::TextCopied {
                generation,
                token,
                text,
            } => {
                if generation
                    == self.preview.as_ref().map_or(u64::MAX, |p| match &p.body {
                        crate::explorer::preview::PreviewBody::Text { doc, .. } => doc.generation,
                        _ => u64::MAX,
                    })
                    && token == self.look_text_copy
                    && let Some(text) = text.filter(|text| !text.is_empty())
                {
                    let text = text.replace('\n', "\r\n");
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                }
            }
            AppEvent::PreviewCreated {
                generation,
                created,
            } => self.handle_preview_created(generation, created, cx),
            AppEvent::ShelfLookEntry {
                generation,
                path,
                entry,
            } => self.handle_shelf_look_entry(generation, path, entry.map(|e| *e), cx),
            AppEvent::ZoomImage { generation, image } => {
                self.handle_zoom_image(generation, image, cx);
            }
            AppEvent::VideoStarted {
                generation,
                path,
                player,
            } => self.handle_video_started(generation, path, player, cx),
            AppEvent::PathFolders {
                request,
                dir,
                folders,
            } => self.handle_path_folders(request, &dir, folders, cx),
            AppEvent::ParentIo { column, event } => self.handle_parent_io(column, event, cx),
            AppEvent::LinkTargets { generation, found } => {
                self.handle_link_targets(generation, found, cx);
            }
            AppEvent::PluginCells { token, outcome } => {
                self.handle_plugin_cells(&token, outcome, cx);
            }
            AppEvent::ShellMenu(event) => self.handle_shell_menu_event(event, cx),
            AppEvent::Tree { node, rel, event } => self.handle_tree_io(node, &rel, event, cx),
        }
    }

    fn handle_io(&mut self, event: IoEvent, cx: &mut Context<Self>) {
        let current = self.dir_service.current_gen();
        match event {
            IoEvent::Listing {
                generation,
                path,
                entries,
                sorted_by,
                complete,
                hidden_count,
                timing,
                cached,
            } if generation == current => {
                if let Some(pending) = self.pending.take_if(|p| p.generation == generation) {
                    let folder_view = pending.folder_view;
                    let kind = pending.kind;
                    let stepped = self.commit_navigation(pending, &path, sorted_by);
                    self.folder_view_on_commit(folder_view, cx);
                    cx.emit(ExplorerEvent::Navigated {
                        path: path.clone(),
                        stepped,
                        kind,
                    });
                }
                let Some(model) = self.model.as_mut().filter(|m| m.generation == generation) else {
                    return;
                };
                let outcome = model.set_snapshot(entries, sorted_by, complete);
                self.hidden_count = hidden_count;
                self.showing_cached = cached;
                self.listing_failure = None;
                if complete {
                    self.last_timing = Some(timing);
                    if self.metrics.first_listing.is_none() {
                        if self.metrics.first_frame.is_some()
                            && self.metrics.timed_listing != Some(generation)
                        {
                            self.metrics.clock = StartClock::Untimed;
                        }
                        self.metrics.listing_ready = true;
                    }
                    // Full content replaced: drop selections that no longer exist (nested tree
                    // rows included, so the whole list).
                    if let Some(view) = self.view() {
                        // A selection that came with the navigation may name entries in another
                        // case (#7): take their spelling before dropping what isn't there.
                        if self.scroll_to_cursor.is_some() {
                            self.selection.adopt_case(&view);
                        }
                        self.selection.retain_existing(&view);
                    }
                }
                if outcome == DeltaOutcome::NeedsRescan {
                    self.reload(cx);
                    return;
                }
                self.after_content_change(cx);
                self.retry_typeahead(complete, cx);
            }
            IoEvent::ListFailed {
                generation,
                path,
                error,
                kind,
                cache,
            } if generation == current => {
                self.list_failed(path, error, kind, cache, cx);
            }
            IoEvent::Delta { generation, delta } if generation == current => {
                self.folder_contents_changed(cx);
                self.apply_folder_delta(generation, delta, cx);
            }
            IoEvent::IsFile { generation, path } if generation == current => {
                self.arrived_at_file(path, cx);
            }
            IoEvent::NeedsRescan { generation } if generation == current => {
                self.folder_contents_changed(cx);
                self.reload(cx);
            }
            // Stale results are dropped.
            _ => {}
        }
    }

    /// Changes reported by the watcher of the folder shown.
    fn apply_folder_delta(
        &mut self,
        generation: Gen,
        mut delta: arke_core::Delta,
        cx: &mut Context<Self>,
    ) {
        self.keep_localized_names(&mut delta);
        let back = self.selection_coming_back(&delta);
        // A merge is running: this one follows it, in order.
        if let Some(merge) = self
            .delta_merge
            .as_mut()
            .filter(|m| m.generation == generation)
        {
            merge.backlog.push(delta);
            return;
        }
        // With folders expanded, rows above the screen may come and go: keep the view.
        let anchor = self.scroll_anchor(None);
        let Some(model) = self.model.as_mut().filter(|m| m.generation == generation) else {
            return;
        };
        if model.delta_too_big(&delta) {
            self.merge_in_background(generation, delta, cx);
            return;
        }
        let removed = delta.removed.clone();
        if model.apply_delta(delta) == DeltaOutcome::NeedsRescan {
            self.reload(cx);
            return;
        }
        self.note_vanished_selection(&removed);
        self.selection.remove_names(&removed);
        self.after_content_change(cx);
        self.reselect_returned(back);
        self.restore_scroll_anchor(anchor);
    }

    /// The selected item named in `delta`'s upserts after it was deleted a moment ago (Word saves
    /// that way, and a slow disk can split it across two batches).
    fn selection_coming_back(&mut self, delta: &arke_core::Delta) -> Option<Arc<str>> {
        let (name, at) = self.vanished_selection.as_ref()?;
        if at.elapsed() > Duration::from_secs(2) {
            self.vanished_selection = None;
            return None;
        }
        if !delta.upserts.iter().any(|e| e.name == *name) {
            return None;
        }
        self.vanished_selection.take().map(|(name, _)| name)
    }

    /// Remembers the sole selected item when `removed` takes it out of the list.
    fn note_vanished_selection(&mut self, removed: &[Arc<str>]) {
        if self.search_mode || self.selection.len() != 1 {
            return;
        }
        if let Some(name) = self.selection.names().next()
            && removed.contains(name)
        {
            self.vanished_selection = Some((Arc::clone(name), Instant::now()));
        }
    }

    /// Selects `back` again (see [`Self::selection_coming_back`]), unless the user picked
    /// something else meanwhile.
    fn reselect_returned(&mut self, back: Option<Arc<str>>) {
        let Some(name) = back else { return };
        if !self.selection.is_empty() {
            return;
        }
        let Some(view) = self.view() else { return };
        if let Some(ix) = view.iter().position(|e| e.name == name) {
            self.selection.select_only(&view, ix);
            self.cursor = Some(ix);
        }
    }

    /// A large folder got more changes than the UI thread applies in a frame: merge them into a
    /// copy of the list on the background executor (one pass, O(n + k log k)) and swap it in,
    /// instead of listing the whole folder again. Changes arriving meanwhile wait their turn.
    fn merge_in_background(
        &mut self,
        generation: Gen,
        delta: arke_core::Delta,
        cx: &mut Context<Self>,
    ) {
        let Some(model) = self.model.as_ref().filter(|m| m.generation == generation) else {
            return;
        };
        let entries = Arc::clone(&model.entries);
        let (spec, version) = (model.sorted_by, model.version);
        let removed = delta.removed.clone();
        let task = cx.spawn(async move |this, cx| {
            let merged = cx
                .background_executor()
                .spawn(async move { arke_core::model::merged(&entries, &delta, spec) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.finish_merge(generation, version, merged, &removed, cx);
            });
        });
        self.delta_merge = Some(DeltaMerge {
            generation,
            backlog: Vec::new(),
            _task: task,
        });
    }

    fn finish_merge(
        &mut self,
        generation: Gen,
        version: u64,
        merged: Vec<Entry>,
        removed: &[Arc<str>],
        cx: &mut Context<Self>,
    ) {
        let Some(merge) = self.delta_merge.take_if(|m| m.generation == generation) else {
            return;
        };
        let anchor = self.scroll_anchor(None);
        let Some(model) = self.model.as_mut().filter(|m| m.generation == generation) else {
            return;
        };
        // The list changed meanwhile (a re-sort finished): list it again, as before.
        if !model.replace_merged(version, merged) {
            self.reload(cx);
            return;
        }
        self.selection.remove_names(removed);
        self.after_content_change(cx);
        self.restore_scroll_anchor(anchor);
        for delta in merge.backlog {
            self.apply_folder_delta(generation, delta, cx);
        }
    }

    /// The folder asked for can't be listed: stay put and say why (or show the error page).
    fn list_failed(
        &mut self,
        path: PathBuf,
        error: String,
        kind: FailKind,
        cache: CacheDisposition,
        cx: &mut Context<Self>,
    ) {
        self.cancel_typeahead();
        self.listing_failure = Some(kind);
        // Navigation can still show the previous folder, which must not be cleared.
        if cache == CacheDisposition::Discard
            && self.showing_cached
            && self
                .model
                .as_ref()
                .is_some_and(|m| same_folder(&m.path, &path))
        {
            self.model = None;
            self.filtered = None;
            self.selection = Selection::default();
            self.cursor = None;
            self.scroll_to_cursor = None;
            self.showing_cached = false;
            self.tree_clear();
        }
        let failed_nav = self.pending.take();
        let restore = failed_nav
            .as_ref()
            .is_some_and(|p| p.kind != NavKind::Refresh);
        if let Some(pending) = failed_nav {
            // Staying put: the folder still on screen gets its own view back
            self.folder_view_on_fail(pending.folder_view, cx);
        }
        self.show_loading = false;
        self.loading_task = None;
        if self.model.is_none() {
            // Nothing to go back to: the list shows an error page and the path bar keeps
            // this location.
            self.failed = Some(FailedNav {
                path: path.clone(),
                reason: error,
            });
        } else if kind == FailKind::Offline {
            // The reason names the server already; with the path in front as well, the toast
            // runs past its four lines and gets cut off.
            self.error = Some(error);
        } else {
            self.error =
                Some(t!("error.open_failed", name = short_path(&path), error = error).into_owned());
        }
        self.error_action = match kind {
            FailKind::NeedsLogin => Some(ErrorAction::Login(path.clone())),
            FailKind::Offline | FailKind::Other => Some(ErrorAction::Retry(path.clone())),
        };
        let offline = kind == FailKind::Offline;
        if offline && let Some(failed) = self.failed.as_mut() {
            failed.reason.push_str(&t!("error.auto_retry"));
        } else if offline && let Some(error) = self.error.as_mut() {
            error.push_str(&t!("error.auto_retry"));
        }
        // Navigation failed: relist the previous folder to restore watching (the old
        // watcher stopped when
        // the generation changed).
        if restore && let Some(back) = self.current_path().map(Path::to_path_buf) {
            self.navigate(back, NavKind::Refresh, cx);
        }
        // Server unreachable: reopen automatically when it comes back (e.g. VPN connects).
        if offline {
            self.schedule_auto_retry(path, cx);
        }
        cx.notify();
    }

    /// The location opened was a file (a full path typed or pasted in the path bar, a command line
    /// argument...): open it with its default app and show its folder with it selected, like
    /// Explorer.
    fn arrived_at_file(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let pending = self.pending.take();
        let kind = pending.as_ref().map_or(NavKind::New, |p| p.kind);
        if let Some(pending) = pending {
            self.folder_view_on_fail(pending.folder_view, cx);
        }
        self.show_loading = false;
        self.loading_task = None;
        // A refresh of a folder that has since become a file only shows the folder around it.
        let kind = if kind == NavKind::Refresh {
            NavKind::New
        } else {
            self.open_file(path.clone(), cx);
            kind
        };
        match (arke_core::path::parent(&path), path.file_name()) {
            (Some(parent), Some(name)) => {
                let name: Arc<str> = name.to_string_lossy().into();
                self.navigate_selecting(parent, kind, Some(name), cx);
            }
            // No folder to show (can't happen for a file); restore watching the current one.
            _ => {
                if let Some(back) = self.current_path().map(Path::to_path_buf) {
                    self.navigate(back, NavKind::Refresh, cx);
                }
            }
        }
        cx.notify();
    }

    fn after_content_change(&mut self, cx: &mut Context<Self>) {
        self.tree_prune();
        self.ensure_sorted(cx);
        self.ensure_filtered(cx);
        self.try_reselect_after_delete();
        self.resolve_cursor();
        cx.notify();
    }

    /// Returns whether the history recorded a step (a new folder, not back, forward or refresh).
    fn commit_navigation(&mut self, pending: PendingNav, path: &Path, sorted_by: SortSpec) -> bool {
        self.failed = None;
        let previous = self.model.as_ref().map(|m| m.path.clone());
        // Where the pane was: the page over it, else the folder.
        let from = self.here();
        let to = Location::Folder(path.to_path_buf());
        let stepped = pending.kind == NavKind::New
            && !pending.fresh
            && from.as_ref().is_some_and(|from| *from != to);
        if pending.fresh {
            self.history = History::default();
        } else {
            self.history.commit(pending.kind, from, &to);
            // A folder opened takes the place of the page over the pane. (The first folder
            // listed under a page that opened first, and a refresh, leave it.)
            if pending.kind != NavKind::Refresh && previous.is_some() {
                self.page = None;
            }
        }
        if pending.kind != NavKind::Refresh {
            // Going up selects the folder we came from; "Open file location" selects the given
            // item.
            let mut keep = pending.select;
            if keep.is_empty()
                && let Some(came_from) = previous
                    .as_deref()
                    .and_then(|prev| child_toward(path, prev))
            {
                keep.push(came_from);
            }
            self.scroll.scroll_to_item(0, ScrollStrategy::Top);
            // The folder we came from goes to the middle, as in Explorer.
            self.scroll_to_cursor = (!keep.is_empty()).then_some(ScrollStrategy::Center);
            self.selection = Selection::default();
            if !keep.is_empty() {
                let first = Arc::clone(&keep[0]);
                self.selection.select_names(keep);
                self.selection.set_cursor_name(Some(first));
            }
            self.cursor = None;
            self.tree_clear();
        }
        // Refresh keeps the selection.
        self.model = Some(DirModel::new(
            path.to_path_buf(),
            pending.generation,
            sorted_by,
        ));
        self.filtered = None;
        self.show_loading = false;
        self.loading_task = None;
        stepped
    }

    /// Restores the cursor by name after the contents or filter change.
    fn resolve_cursor(&mut self) {
        let Some(view) = self.view() else {
            self.cursor = None;
            return;
        };
        self.cursor = self.selection.cursor_index(&view, self.cursor);
        // Still placing a selection that came with a navigation: its names may come from a path in
        // another case than the folder's entries (#7).
        if self.cursor.is_none()
            && self.scroll_to_cursor.is_some()
            && self.selection.adopt_case(&view)
        {
            self.cursor = self.selection.cursor_index(&view, None);
        }
        if let Some(strategy) = self.scroll_to_cursor
            && let Some(ix) = self.cursor
        {
            self.scroll_to_index(ix, strategy);
            self.scroll_to_cursor = None;
        }
    }

    // ───────────────────────── Sorting ─────────────────────────

    /// The user picked a sort (column header): show it and remember it for this folder.
    pub(crate) fn set_sort(&mut self, sort: SortSpec, cx: &mut Context<Self>) {
        self.apply_sort(sort, cx);
        self.remember_folder_view(cx);
    }

    /// The order the list is kept in: the chosen sort, plus the date sections while the list is
    /// grouped by a date with folders kept apart, so folders go into their date's section (#286).
    pub(crate) fn list_sort(&self) -> SortSpec {
        let grouped = self.group_rows && self.view_mode != ViewMode::Columns;
        let spec = SortSpec {
            sections: grouped.then(|| groups::day_buckets(self.services.shell.as_ref())),
            ..self.sort
        };
        if spec.date_sections().is_some() {
            spec
        } else {
            self.sort
        }
    }

    /// Shows the list in `sort` without recording it anywhere (defaults, remembered views).
    fn apply_sort(&mut self, sort: SortSpec, cx: &mut Context<Self>) {
        self.sort = sort;
        self.tree_resort();
        self.parent_resort();
        self.ensure_sorted(cx);
        cx.notify();
    }

    /// Resorts on the background executor if the list order doesn't match the chosen sort
    /// (100k items take tens of ms, too slow for the UI thread).
    ///
    /// Sorting by size uses the background-computed folder sizes (`explorer_sizes.rs`). Resort when
    /// sizes change or when the list changes, since listings from the service carry no folder
    /// sizes.
    pub(super) fn ensure_sorted(&mut self, cx: &mut Context<Self>) {
        let Some(model) = &self.model else { return };
        let want = self
            .sort
            .uses(SortColumn::Size)
            .then(|| self.folder_sizes.revision())
            .flatten();
        let have = self
            .size_order
            .filter(|o| (o.0, o.1) == (model.generation, model.version))
            .map(|o| o.2);
        let want_type = self
            .sort
            .uses(SortColumn::Type)
            .then(arke_core::format::type_names_version);
        let list_sort = self.list_sort();
        let key = (model.generation, model.version, list_sort, want, want_type);
        // Column and direction already match; only folder sizes (or type names) are out of date.
        let only_sizes = model.sorted_by == list_sort;
        if (only_sizes && have == want && self.type_order == want_type)
            || self.sort_inflight == Some(key)
        {
            return;
        }
        // The order was sorted by folder sizes, but for an older listing.
        let listing_changed = self
            .size_order
            .is_some_and(|o| (o.0, o.1) != (model.generation, model.version));
        if only_sizes
            && self.sort.uses(SortColumn::Size)
            && !listing_changed
            && self.folder_sizes.computing()
        {
            // Folder sizes are still coming in: the rows keep their places (sizes fill in where
            // they are) and the list reorders once, when the last one is known. Reordering as
            // each arrived made the rows jump around under the pointer. Not when the listing
            // changed meanwhile (a fresh listing knows no folder sizes, so its folders come in
            // name order): that sorts once now with the sizes known so far.
            return;
        }
        let spec = list_sort;
        let sizes = want.map(|_| self.folder_sizes.snapshot());
        let (generation, version) = (model.generation, model.version);
        if only_sizes && model.entries.len() <= INLINE_SORT_MAX {
            // Small lists sort inline (under 1 ms) so a refresh doesn't briefly show name order.
            let sorted = sort_entries(&model.entries, spec, sizes.as_deref());
            self.apply_sorted(sorted, spec, want, want_type, cx);
            return;
        }
        self.sort_inflight = Some(key);
        let entries = Arc::clone(&model.entries);
        self.sort_task = Some(cx.spawn(async move |this, cx| {
            let sorted = cx
                .background_executor()
                .spawn(async move { sort_entries(&entries, spec, sizes.as_deref()) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.sort_inflight = None;
                if let Some(model) = this.model.as_ref()
                    && model.generation == generation
                    && model.version == version
                    && this.list_sort() == spec
                {
                    this.apply_sorted(sorted, spec, want, want_type, cx);
                    // The user changed the sort: keep the selected item on screen. Don't scroll
                    // when only folder sizes arrived.
                    if !only_sizes && let Some(ix) = this.cursor {
                        this.scroll_to_index(ix, ScrollStrategy::Nearest);
                    }
                }
                // Resort if anything changed or the sort was switched again meanwhile.
                this.ensure_sorted(cx);
            });
        }));
    }

    /// Swaps in the sorted list. `sizes_rev` is the folder size version used (`None` if unused).
    fn apply_sorted(
        &mut self,
        sorted: Vec<Entry>,
        spec: SortSpec,
        sizes_rev: Option<u64>,
        type_rev: Option<u32>,
        cx: &mut Context<Self>,
    ) {
        let Some(model) = self.model.as_mut() else {
            return;
        };
        model.replace_sorted(Arc::new(sorted), spec);
        self.type_order = type_rev;
        self.size_order = sizes_rev.map(|rev| (model.generation, model.version, rev));
        self.ensure_filtered(cx);
        self.resolve_cursor();
        cx.notify();
    }

    // ───────────────────────── Filter and search ─────────────────────────

    /// The displayed list: filter results when there's a query, otherwise the whole folder.
    pub(crate) fn view(&self) -> Option<Arc<Vec<Entry>>> {
        let model = self.model.as_ref()?;
        // 插件目录过滤器与内置名称/拼音过滤正交叠加：命中当前键时以插件过滤结果为准。
        let base = if let Some(key) = self.plugin_filter_key()
            && let Some(result) = self
                .plugin_filter_results
                .as_ref()
                .filter(|result| result.key == key)
        {
            Arc::clone(&result.entries)
        } else if self.is_filtering()
            && let Some(f) = self
                .filtered
                .as_ref()
                .filter(|f| f.key.0 == model.generation)
        {
            // Keep the previous result while the filter recomputes so the full list doesn't flash
            // back.
            Arc::clone(&f.entries)
        } else if let Some(tree) = self.tree_view() {
            tree
        } else {
            Arc::clone(&model.entries)
        };
        // 插件列排序作用于基线排序之上；未求值行稳定排后，结果到达后重新 view() 即更新。
        if self.plugin_columns.sort_keys.is_empty() {
            return Some(base);
        }
        Some(Arc::new(self.plugin_columns.sorted(&base, &model.path)))
    }

    /// No name and no filters to search for (blank, or `content:""` still being typed).
    pub(crate) fn nothing_to_search(&self) -> bool {
        // The clock only shifts date ranges, which doesn't change whether there are any.
        Query::parse(&self.query, Clock::default()).is_empty()
    }

    fn is_filtering(&self) -> bool {
        !self.search_mode && !self.query.trim().is_empty()
    }

    fn ensure_filtered(&mut self, cx: &mut Context<Self>) {
        if !self.is_filtering() {
            self.filtered = None;
            self.filter_inflight = None;
            self.filter_task = None;
            self.content_filter = None;
            return;
        }
        let Some(model) = &self.model else { return };
        let key: FilterKey = (
            model.generation,
            model.version,
            model.sorted_by,
            self.query.clone(),
        );
        if self.filtered.as_ref().is_some_and(|f| f.key == key)
            || self.filter_inflight.as_ref() == Some(&key)
        {
            return;
        }
        let entries = Arc::clone(&model.entries);
        let query = Query::parse(&self.query, crate::win::clock());
        if query.content_needle().is_some() {
            self.start_content_filter(key, entries, query, cx);
            return;
        }
        self.content_filter = None;
        if entries.len() <= INLINE_FILTER_MAX {
            let result = filter_by_query(&entries, &query).unwrap_or_default();
            self.filtered = Some(Filtered {
                key,
                entries: Arc::new(result),
            });
            self.filter_inflight = None;
            self.filter_task = None;
            self.drop_filtered_out();
            return;
        }
        self.filter_inflight = Some(key.clone());
        self.filter_task = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { filter_by_query(&entries, &query).unwrap_or_default() })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.filter_inflight = None;
                let current = this
                    .model
                    .as_ref()
                    .map(|m| (m.generation, m.version, m.sorted_by, this.query.clone()));
                if this.is_filtering() && current.as_ref() == Some(&key) {
                    this.filtered = Some(Filtered {
                        key,
                        entries: Arc::new(result),
                    });
                    this.drop_filtered_out();
                    this.resolve_cursor();
                    cx.notify();
                }
                // Recompute if anything changed or the query was edited meanwhile.
                this.ensure_filtered(cx);
            });
        }));
    }

    /// A new filter result is on screen: items it hides leave the selection (and the cursor), so
    /// the selection bar, the preview and every action (delete, cut, drag, ...) only ever see
    /// visible items. They don't come back when the filter is cleared.
    fn drop_filtered_out(&mut self) {
        if !self.is_filtering() {
            return;
        }
        if let Some(view) = self.view() {
            self.selection.retain_visible(&view);
            self.click_select = None;
        }
    }

    fn on_filter_event(
        &mut self,
        _: &Entity<TextInput>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Changed => {
                let query = self.filter_input.read(cx).committed_text();
                if query != self.query {
                    self.query = query;
                    self.scope_strip_open = false;
                    self.filter_menu = None;
                    self.on_query_changed(cx);
                }
            }
            InputEvent::Confirm => {
                // 插件搜索结果优先：前缀触发或内置/索引无命中时，Enter 执行第一条插件命中。
                if self.search_mode
                    && self.search_global
                    && !self.plugin_search_hits.is_empty()
                    && (self.plugin_search_prefix
                        || self
                            .search_results
                            .as_ref()
                            .is_none_or(|results| results.hits.is_empty()))
                {
                    self.run_plugin_search_hit(0, window, cx);
                    return;
                }
                // On "Similar results": opens or closes them.
                if self.search_mode && self.similar_focused() {
                    self.toggle_similar(cx);
                    return;
                }
                // Enter opens the item under the cursor, or the first one if there's no cursor.
                let ix = if self.search_mode {
                    self.search_cursor
                } else {
                    self.cursor
                }
                .unwrap_or(0);
                if ix < self.list_len() {
                    // A folder opens in the list: the cursor goes there, as with a click, so the
                    // search box doesn't stay focused and pop its options open (#76). So may a
                    // shortcut, which opens its folder here too.
                    let shortcut =
                        |p: &Path| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk"));
                    if self
                        .path_at(ix)
                        .is_some_and(|(path, is_dir)| is_dir || shortcut(&path))
                    {
                        window.focus(&self.list_focus, cx);
                    }
                    self.open_index(ix, cx);
                }
            }
            InputEvent::Cancel => {
                self.reset_filter(cx);
                window.focus(&self.list_focus, cx);
                cx.notify();
            }
        }
    }

    fn on_query_changed(&mut self, cx: &mut Context<Self>) {
        self.cancel_typeahead();
        if self.search_mode {
            self.update_search(cx);
        } else {
            self.ensure_filtered(cx);
            self.resolve_cursor();
            self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        }
        cx.notify();
    }

    /// Clears the filter text and leaves search mode. The computer search page keeps its scope
    /// instead, running the now empty query so its results go with the text.
    pub(crate) fn reset_filter(&mut self, cx: &mut Context<Self>) {
        if !self.query.is_empty() {
            self.filter_input
                .update(cx, |input, cx| input.set_text("", cx));
        }
        self.query.clear();
        if self.computer_page {
            // The search page keeps its scope: the cleared text runs through the query pipeline so
            // the pending query and its results go (`TextInput::set_text` only notifies the view).
            self.on_query_changed(cx);
            return;
        }
        self.set_search_mode(false, cx);
        self.ensure_filtered(cx);
    }

    /// Input placeholders. They're set at creation, so reset them when the language or search mode
    /// changes.
    fn refresh_placeholders(&mut self, locale: &str, cx: &mut Context<Self>) {
        let filter = self.filter_placeholder(locale, false);
        // The next frame fits it to the box's width again.
        self.reset_placeholder_fit();
        let path = t!("path.placeholder", locale = locale).to_string();
        self.filter_input
            .update(cx, |input, cx| input.set_placeholder(filter, cx));
        self.path_input
            .update(cx, |input, cx| input.set_placeholder(path, cx));
    }

    fn set_search_mode(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.search_mode == on {
            return;
        }
        self.search_mode = on;
        self.refresh_placeholders(&rust_i18n::locale(), cx);
        if on {
            self.update_search(cx);
        } else {
            self.search.stop();
            self.search_root = None;
            self.search_in = None;
            self.search_results = None;
            self.search_sort = None;
            self.search_relevance = None;
            self.search_gone.clear();
            self.search_cursor = None;
            self.reset_search_pick();
            // Back to "this folder": the next search starts with subfolders.
            self.search_global = false;
            self.global_task = None;
            if let Some(cancel) = self.plugin_search_cancel.take() {
                cancel.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            self.plugin_search_serial += 1;
            self.plugin_search_task = None;
            self.plugin_search_hits.clear();
            self.plugin_search_prefix = false;
        }
        self.ensure_filtered(cx);
        self.resolve_cursor();
        cx.notify();
    }

    /// Updates the subfolder search for the current query and folder. Rewalks only when the root or
    /// hidden setting changes.
    fn update_search(&mut self, cx: &mut Context<Self>) {
        // A new query starts a new selection.
        self.reset_search_pick();
        if self.search_global {
            self.run_global(cx);
            return;
        }
        if self.nothing_to_search() {
            // No query means no walk; keep an existing walk so typing again doesn't restart it.
            self.search_results = None;
            self.search_cursor = None;
            if self.search_root.is_some() {
                self.search.set_query("", crate::win::clock());
            }
            cx.notify();
            return;
        }
        let Some(root) = self
            .search_in
            .clone()
            .or_else(|| self.current_path().map(Path::to_path_buf))
        else {
            return;
        };
        let key = (root.clone(), self.show_hidden);
        // Names as typed first; similar ones once asked for (#396, `explorer_similar.rs`).
        let query = self.search_query();
        if self.search_root.as_ref() == Some(&key) {
            self.search.set_parsed(query);
        } else {
            self.search.start_parsed(root, self.show_hidden, query);
            self.search_root = Some(key);
            self.search_gone.clear();
        }
        self.search_scroll.scroll_to_item(0, ScrollStrategy::Top);
        self.search_cursor = None;
        self.similar_focus = false;
    }

    fn handle_search(&mut self, results: SearchResults, cx: &mut Context<Self>) {
        if !self.search_mode
            || self.search_global
            || results.generation != self.search.current_gen()
        {
            return;
        }
        if self.fall_back_to_similar(&results) {
            self.search_results = None;
            self.search_cursor = None;
            self.reset_search_pick();
            cx.notify();
            return;
        }
        let results = self.without_gone(results);
        let results = self.arrange_results(results);
        self.show_search_results(results);
        cx.notify();
    }

    /// Fresh results in the order the header chose (they arrive in relevance order). Sorting a
    /// few thousand hits takes about a millisecond, and only happens once a header was clicked.
    pub(super) fn arrange_results(&mut self, mut results: SearchResults) -> SearchResults {
        self.search_relevance = None;
        if let Some(sort) = self.search_sort {
            self.search_relevance = Some(Arc::clone(&results.hits));
            results.hits = Arc::new(similar::sort_hits(&results.hits, results.similar, sort));
        }
        results
    }

    /// A search results header was clicked: sort by that column, flip it, or (a third click) go
    /// back to relevance. The results on screen are reordered without searching again, and the
    /// cursor stays on its hit.
    pub(super) fn click_search_header(
        &mut self,
        column: arke_core::SearchColumn,
        cx: &mut Context<Self>,
    ) {
        self.search_sort = arke_core::SearchSort::after_click(self.search_sort, column);
        let Some(results) = self.search_results.as_mut() else {
            cx.notify();
            return;
        };
        let at = self
            .search_cursor
            .and_then(|ix| results.hits.get(ix).cloned());
        let relevance = self
            .search_relevance
            .take()
            .unwrap_or_else(|| Arc::clone(&results.hits));
        match self.search_sort {
            Some(sort) => {
                results.hits = Arc::new(similar::sort_hits(&relevance, results.similar, sort));
                self.search_relevance = Some(relevance);
            }
            None => results.hits = relevance,
        }
        if let Some(hit) = at
            && let Some(ix) = results.hits.iter().position(|h| Arc::ptr_eq(h, &hit))
        {
            self.search_cursor = Some(ix);
            let row = self.search_row_of(ix);
            self.search_scroll
                .scroll_to_item(row, ScrollStrategy::Nearest);
        } else {
            self.search_scroll.scroll_to_item(0, ScrollStrategy::Top);
        }
        cx.notify();
    }

    /// Whether the hit (below `root`) was deleted or moved away.
    fn hit_gone(&self, root: &Path, hit: &arke_core::SearchHit) -> bool {
        let path = root.join(&*hit.rel);
        self.search_gone
            .iter()
            .any(|g| arke_core::path::is_same_or_inside(&path, g))
    }

    /// `results` without hits that were deleted or moved away (see `search_gone`).
    pub(crate) fn without_gone(&self, mut results: SearchResults) -> SearchResults {
        if self.search_gone.is_empty() {
            return results;
        }
        let gone = |hit: &arke_core::SearchHit| self.hit_gone(&results.root, hit);
        if results.hits.iter().any(|hit| gone(hit)) {
            // The similar ones stay last and counted apart.
            let split = results.hits.len().saturating_sub(results.similar);
            results.similar = results.hits[split..]
                .iter()
                .filter(|hit| !gone(hit))
                .count();
            let kept: Vec<_> = results
                .hits
                .iter()
                .filter(|hit| !gone(hit))
                .cloned()
                .collect();
            let dropped = results.hits.len() - kept.len();
            results.matched = results
                .matched
                .saturating_sub(u32::try_from(dropped).unwrap_or(u32::MAX));
            results.hits = Arc::new(kept);
        }
        results
    }

    /// Items an operation deleted or moved away leave the search results now, and stay out of
    /// later results of the same walk.
    pub(crate) fn forget_search_hits(&mut self, removed: &[PathBuf], cx: &mut Context<Self>) {
        if removed.is_empty() || !self.search_mode {
            return;
        }
        self.search_gone.extend(removed.iter().cloned());
        if let Some(results) = self.search_results.take() {
            let results = self.without_gone(results);
            // The relevance order loses them too.
            if let Some(relevance) = self.search_relevance.take() {
                let kept: Vec<_> = relevance
                    .iter()
                    .filter(|hit| !self.hit_gone(&results.root, hit))
                    .cloned()
                    .collect();
                self.search_relevance = Some(Arc::new(kept));
            }
            let len = results.hits.len();
            self.search_cursor = self
                .search_cursor
                .filter(|_| len > 0)
                .map(|ix| ix.min(len.saturating_sub(1)));
            self.search_results = Some(results);
            self.sync_search_pick();
        }
        cx.notify();
    }

    /// Rows renamed in the search results take their new names there, and the walk's late hits
    /// under the old paths are dropped (they are in `search_gone`, like a move's).
    pub(crate) fn rename_search_hits(
        &mut self,
        renamed: &[(PathBuf, String)],
        cx: &mut Context<Self>,
    ) {
        fn retaken(
            hits: &Arc<Vec<Arc<arke_core::SearchHit>>>,
            new_names: &std::collections::HashMap<String, String>,
        ) -> Arc<Vec<Arc<arke_core::SearchHit>>> {
            Arc::new(
                hits.iter()
                    .map(|hit| match new_names.get(&*hit.rel.to_lowercase()) {
                        Some(name) => Arc::new(arke_core::SearchHit {
                            rel: arke_core::tree::join(arke_core::tree::parent(&hit.rel), name),
                            entry: hit.entry.renamed(name),
                            snippet: hit.snippet.clone(),
                        }),
                        None => Arc::clone(hit),
                    })
                    .collect(),
            )
        }
        if renamed.is_empty() || !self.search_mode {
            return;
        }
        let Some(mut results) = self.search_results.take() else {
            return;
        };
        // The hits below the root take the new names; rows added from elsewhere don't show there.
        let new_names: std::collections::HashMap<String, String> = renamed
            .iter()
            .filter(|(path, _)| path.starts_with(&results.root))
            .filter_map(|(path, name)| {
                let rel = path.strip_prefix(&results.root).ok()?;
                Some((rel.to_string_lossy().to_lowercase(), name.clone()))
            })
            .collect();
        if new_names.is_empty() {
            self.search_results = Some(results);
            return;
        }
        self.search_gone
            .extend(renamed.iter().map(|(path, _)| path.clone()));
        results.hits = retaken(&results.hits, &new_names);
        // The relevance order holds the same hits: it takes the new names too.
        self.search_relevance = self
            .search_relevance
            .as_ref()
            .map(|hits| retaken(hits, &new_names));
        let len = results.hits.len();
        self.search_cursor = self
            .search_cursor
            .filter(|_| len > 0)
            .map(|ix| ix.min(len.saturating_sub(1)));
        self.search_results = Some(results);
        self.sync_search_pick();
        cx.notify();
    }

    /// The hits the walk's late results leave out: deleted, moved away or renamed.
    #[cfg(test)]
    pub(crate) fn search_gone_for_test(&self) -> &[PathBuf] {
        &self.search_gone
    }

    pub(crate) fn focus_filter(
        &mut self,
        _: &FocusFilter,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // In Quick Look on a PDF, Ctrl+F finds in the page instead of filtering the folder.
        if self.quick_look
            && self.preview.as_ref().is_some_and(|preview| {
                matches!(&preview.body, preview::PreviewBody::Pdf(view) if view.render.text.is_some())
            })
        {
            self.open_pdf_find(window, cx);
            return;
        }
        // A Markdown page has no find until its source is edited: Ctrl+F stays in the card
        // instead of filtering the folder behind it.
        if self.markdown_page_open() {
            return;
        }
        // Over Quick Look's text, Ctrl+F finds in the text instead of filtering the folder.
        if self.open_text_find(window, cx) {
            return;
        }
        // Already in the box while searching subfolders or this PC (Ctrl+K, Ctrl+Shift+F): Ctrl+F
        // goes back to this folder, the typed text kept (#388).
        let in_box = self
            .filter_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        if in_box && self.scope() != scope::Scope::Here {
            self.set_scope(scope::Scope::Here, cx);
        }
        self.focus_filter_input(window, cx);
    }

    pub(crate) fn focus_search(
        &mut self,
        _: &FocusSearch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_scope(scope::Scope::Subfolders, cx);
        self.focus_filter_input(window, cx);
    }

    pub(crate) fn focus_computer_search(
        &mut self,
        _: &FocusComputerSearch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // In a folder pane the whole PC search lives in its own tab: the workspace opens or
        // reuses it, with the typed text. The search page keeps its scope and just takes focus.
        if self.request_scope(scope::Scope::Computer, cx) {
            return;
        }
        self.focus_filter_input(window, cx);
    }

    fn toggle_search_mode(
        &mut self,
        _: &ToggleSearchMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let next = if self.search_mode {
            scope::Scope::Here
        } else {
            scope::Scope::Subfolders
        };
        self.set_scope(next, cx);
        self.focus_filter_input(window, cx);
    }

    #[cfg(test)]
    pub(crate) fn filter_focused_for_test(&self, window: &Window, cx: &App) -> bool {
        self.filter_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window)
    }

    fn focus_filter_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_typeahead();
        self.panel_dismissed = false;
        self.filter_input.update(cx, TextInput::select_all_text);
        let focus = self.filter_input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        cx.notify();
    }

    /// Down in the filter box: focus the list and select the first item (or keep the cursor).
    fn filter_to_list(&mut self, _: &SelectNext, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.list_focus, cx);
        if self.search_mode && self.similar_focused() {
            cx.notify();
            return;
        }
        let ix = if self.search_mode {
            self.search_cursor
        } else {
            self.cursor
        }
        .unwrap_or(0);
        self.select_index(ix, cx);
    }

    // ───────────────────────── Selection and opening ─────────────────────────

    fn entry_count(&self) -> usize {
        self.model.as_ref().map_or(0, |m| m.entries.len())
    }

    /// Length of the displayed list (filter or search results).
    fn list_len(&self) -> usize {
        if self.search_mode {
            self.search_results.as_ref().map_or(0, |r| r.hits.len())
        } else {
            self.view().map_or(0, |v| v.len())
        }
    }

    const fn current_cursor(&self) -> Option<usize> {
        if self.search_mode {
            self.search_cursor
        } else {
            self.cursor
        }
    }

    pub(crate) fn select_index(&mut self, ix: usize, cx: &mut Context<Self>) {
        // While renaming, arrow keys belong to the input.
        if self.renaming.is_some() {
            return;
        }
        let len = self.list_len();
        if len == 0 {
            return;
        }
        let ix = ix.min(len - 1);
        // Unsaved text in Quick Look would go with the preview: the selection waits for a save.
        if self.cursor != Some(ix) && self.text_has_unsaved() {
            self.notice = Some(t!("preview.save_first").into_owned());
            cx.notify();
            return;
        }
        if self.search_mode {
            self.search_select_only(ix);
            let row = self.search_row_of(ix);
            self.search_scroll
                .scroll_to_item(row, ScrollStrategy::Nearest);
        } else if let Some(view) = self.view() {
            // Arrow keys never land in a collapsed section; type to select and the like open it.
            self.reveal_item(ix);
            self.selection.select_only(&view, ix);
            self.cursor = Some(ix);
            self.scroll_to_cursor = None;
            self.scroll_to_index(ix, ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    /// Shift+arrow: select from the anchor to `ix`.
    fn extend_index(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.cancel_typeahead();
        if self.renaming.is_some() {
            return;
        }
        if self.search_mode {
            self.search_extend(ix, cx);
            return;
        }
        let Some(view) = self.view() else { return };
        if view.is_empty() {
            return;
        }
        let ix = ix.min(view.len() - 1);
        self.selection.extend_to(&view, ix, false);
        self.drop_hidden_selection();
        self.cursor = Some(ix);
        self.scroll_to_index(ix, ScrollStrategy::Nearest);
        cx.notify();
    }

    fn grid_active(&self) -> bool {
        self.view_mode == ViewMode::Icons && !self.search_mode
    }

    /// Scrolls to item `ix` (converted to a row in grid view).
    pub(super) fn scroll_to_index(&self, ix: usize, strategy: ScrollStrategy) {
        let row = if self.grid_active() {
            // Grouped grid scrolls by slot.
            self.grid_groups()
                .map_or_else(|| ix / self.grid_cols.max(1), |g| g.slot_of(ix))
        } else {
            // Headers take rows when grouped.
            self.display_row(ix)
        };
        self.scroll.scroll_to_item(row, strategy);
    }

    /// The user picked a view mode: show it and remember it for this folder.
    pub(crate) fn pick_view_mode(&mut self, mode: ViewMode, cx: &mut Context<Self>) {
        if self.view_mode == mode {
            return;
        }
        self.view_cue.fire();
        self.set_view_mode(mode, cx);
        self.remember_folder_view(cx);
    }

    /// Shows `mode` without recording it anywhere (defaults, remembered views).
    fn set_view_mode(&mut self, mode: ViewMode, cx: &mut Context<Self>) {
        if self.view_mode == mode {
            return;
        }
        self.view_mode = mode;
        // Grouped by a date, folders go into the date sections only outside column view.
        self.ensure_sorted(cx);
        self.recenter_grid |= mode == ViewMode::Icons;
        if mode != ViewMode::Details {
            self.tree_clear();
        }
        if mode != ViewMode::Columns {
            // Stops the parent column's watch, also in a tab not drawn right now.
            self.parent_column = None;
        }
        if let Some(ix) = self.cursor {
            self.scroll_to_index(ix, ScrollStrategy::Center);
        } else {
            self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        }
        cx.notify();
    }

    fn view_details(&mut self, _: &ViewDetails, _: &mut Window, cx: &mut Context<Self>) {
        self.pick_view_mode(ViewMode::Details, cx);
    }

    fn move_left(&mut self, _: &MoveLeft, w: &mut Window, cx: &mut Context<Self>) {
        if self.text_key_horizontal(-1, false, false, cx) {
            return;
        }
        self.cancel_typeahead();
        // Quick Look on a video seeks first; a PDF turns pages; otherwise the Details tree
        // collapses.
        if self.seek_quick_look_video(-preview::SEEK_STEP_MS, cx)
            || self.turn_pdf_page(preview::PageTurn::Prev, cx)
            || self.tree_left(cx)
        {
            return;
        }
        if self.grid_active() {
            self.select_index(self.target(Step::Left, w), cx);
        } else if self.columns_active() {
            // Column view: Left goes up.
            self.go_up(&GoUp, w, cx);
        }
    }

    fn move_right(&mut self, _: &MoveRight, w: &mut Window, cx: &mut Context<Self>) {
        if self.text_key_horizontal(1, false, false, cx) {
            return;
        }
        self.cancel_typeahead();
        if self.seek_quick_look_video(preview::SEEK_STEP_MS, cx)
            || self.turn_pdf_page(preview::PageTurn::Next, cx)
            || self.tree_right(cx)
        {
            return;
        }
        if self.grid_active() {
            self.select_index(self.target(Step::Right, w), cx);
        } else if self.columns_active()
            && let Some(ix) = self.current_cursor()
            && self.path_at(ix).is_some_and(|(_, is_dir)| is_dir)
        {
            // Column view: Right enters the folder.
            self.open_index(ix, cx);
        }
    }

    fn view_columns(&mut self, _: &ViewColumns, _: &mut Window, cx: &mut Context<Self>) {
        self.pick_view_mode(ViewMode::Columns, cx);
    }

    /// Height taken outside the list: top bar, context bar, column header, bottom margin and list
    /// padding.
    fn list_chrome() -> Pixels {
        theme::h_bar() + theme::h_ctx() + theme::h_header() + theme::paper_gap() + theme::s_8()
    }

    fn on_path_event(
        &mut self,
        _: &Entity<TextInput>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Confirm => self.confirm_path(window, cx),
            InputEvent::Cancel => self.stop_edit_path(window, cx),
            InputEvent::Changed => self.refresh_suggestions(cx),
        }
    }

    fn on_settings_changed(&mut self, settings: Entity<SettingsStore>, cx: &mut Context<Self>) {
        let settings = settings.read(cx).settings.clone();
        // Saved SFTP locations may sign in with a key file (settings load after startup).
        for place in &settings.remote_places {
            if let Some(url) = arke_core::remote::RemoteUrl::from_path(&place.url) {
                self.services
                    .remotes
                    .set_key_file(&url, place.key_file.clone());
            }
        }
        self.density = settings.density;
        if settings.preview_pane && !self.preview_pane {
            self.preview_cue.fire();
        }
        self.preview_pane = settings.preview_pane;
        self.sync_preview_plugins(&settings, cx);
        let custom_text_extensions = settings.custom_text_extensions.clone();
        if custom_text_extensions != self.custom_text_extensions {
            let before = arke_core::filetype::parse_extension_list(&self.custom_text_extensions);
            let after = arke_core::filetype::parse_extension_list(&custom_text_extensions);
            self.custom_text_extensions = custom_text_extensions;
            // Only a preview whose file changed sides (plain text now, or no longer) is read
            // again: typing into the list doesn't reload the preview on every keystroke.
            let switched = self.preview.as_ref().is_some_and(|preview| {
                let extension = preview.entry.extension();
                before.iter().any(|listed| listed == extension)
                    != after.iter().any(|listed| listed == extension)
            });
            if switched
                && let Some((path, entry)) = self
                    .preview
                    .as_ref()
                    .map(|preview| (preview.path.clone(), preview.entry.clone()))
            {
                let pdf_target = self.pdf_target();
                self.start_preview(path, entry, pdf_target, cx);
            }
        }
        self.show_extensions = settings.show_extensions;
        self.show_checkboxes = settings.show_checkboxes;
        if self.group_rows != settings.group_rows {
            self.group_rows = settings.group_rows;
            self.ensure_sorted(cx);
        }
        self.show_thumbnails = settings.show_thumbnails;
        self.network_thumbnails = settings.network_thumbnails;
        self.place_names = settings.place_names.clone();
        self.tree_setting(settings.details_tree);
        if settings.language != self.language {
            self.language = settings.language;
            // Use the language from settings rather than the global locale; main's observer may not
            // have run yet.
            self.refresh_placeholders(&settings.language.locale(), cx);
        }
        // New default sort/view: with per-folder memory on, folders without a remembered view
        // show the defaults and remembered ones keep theirs. With it off, tabs still on the old
        // defaults follow and tabs changed by hand keep theirs.
        // Folder placement always follows the setting.
        let policy = self.folder_view_settings(settings.remember_folder_views);
        let defaults = (settings.default_sort(), settings.default_view);
        if defaults != self.seen_defaults {
            use folder_view::DefaultsPolicy;
            let (old_sort, old_view) = std::mem::replace(&mut self.seen_defaults, defaults);
            let follow_sort = match policy {
                DefaultsPolicy::Follow => true,
                DefaultsPolicy::FollowUnchanged => self.sort.same_order(&old_sort),
                DefaultsPolicy::Keep | DefaultsPolicy::KeepSort => false,
            };
            let follow_view = match policy {
                DefaultsPolicy::Follow | DefaultsPolicy::KeepSort => true,
                DefaultsPolicy::FollowUnchanged => self.view_mode == old_view,
                DefaultsPolicy::Keep => false,
            };
            let mut sort = if follow_sort { defaults.0 } else { self.sort };
            sort.mixed = defaults.0.mixed;
            sort.always_first = defaults.0.always_first;
            if sort != self.sort {
                self.apply_sort(sort, cx);
            }
            if follow_view && defaults.1 != self.view_mode {
                self.set_view_mode(defaults.1, cx);
            }
        }
        let show_hidden = settings.show_hidden;
        // Hidden rules (dotfiles, protected system files) live in core; set them and check whether
        // they changed.
        arke_core::entry::set_hidden_rules(settings.hide_dotfiles, settings.show_protected);
        let rules = arke_core::entry::hidden_rules_version();
        // Showing hidden items applies to all tabs (global, like Explorer).
        if show_hidden != self.show_hidden || rules != self.hidden_rules {
            self.hidden_rules = rules;
            self.show_hidden = show_hidden;
            self.reload(cx);
            self.parent_relist();
            if self.search_mode {
                self.update_search(cx);
            }
        }
        cx.notify();
    }

    /// Split panes are half width, so outside compact density their rows are tighter than the
    /// density's.
    pub(crate) fn row_height(&self) -> Pixels {
        match self.density {
            Density::Compact => theme::h_row_compact(),
            _ if self.pane.split => theme::h_row_tight(),
            Density::Standard => theme::h_row(),
            Density::Comfortable => theme::h_row_comfortable(),
        }
    }

    fn page_rows(&self, window: &Window) -> usize {
        let height: Pixels = window.viewport_size().height - Self::list_chrome();
        ((height / self.row_height()).floor() as usize).max(1)
    }

    /// Where `step` goes, skipping the items of collapsed sections.
    fn target(&self, step: Step, window: &Window) -> usize {
        let to = self.target_unchecked(step, window);
        if self.collapsed_groups.is_empty() || self.search_mode {
            return to;
        }
        let forward = matches!(
            step,
            Step::Next | Step::Right | Step::PageDown | Step::First
        );
        self.skip_collapsed(to, forward)
            .or_else(|| self.skip_collapsed(to, !forward))
            .unwrap_or_else(|| self.current_cursor().unwrap_or(0))
    }

    fn target_unchecked(&self, step: Step, window: &Window) -> usize {
        let cur = self.current_cursor();
        // Grid view: up/down moves a whole row; page moves a screen of rows.
        let (stride, page) = if self.grid_active() {
            let cols = self.grid_cols.max(1);
            let rows =
                ((window.viewport_size().height - Self::list_chrome()) / self.tile().h).floor();
            (cols, (rows as usize).max(1) * cols)
        } else {
            (1, self.page_rows(window))
        };
        // Grouped grid: up/down goes to the same column of the adjacent row (a section's last row
        // may be short).
        if self.grid_active()
            && let (Some(groups), Some(i)) = (self.grid_groups(), cur)
        {
            let rows = isize::try_from((page / stride).max(1)).unwrap_or(1);
            match step {
                Step::Prev => return groups.step(i, -1),
                Step::Next => return groups.step(i, 1),
                Step::PageUp => return groups.step(i, -rows),
                Step::PageDown => return groups.step(i, rows),
                _ => {}
            }
        }
        match step {
            Step::Prev => cur.map_or(0, |i| i.saturating_sub(stride)),
            Step::Next => cur.map_or(0, |i| (i + stride).min(self.list_len().saturating_sub(1))),
            Step::Left => cur.map_or(0, |i| i.saturating_sub(1)),
            Step::Right => cur.map_or(0, |i| i + 1),
            Step::PageUp => cur.map_or(0, |i| i.saturating_sub(page)),
            Step::PageDown => cur.map_or(0, |i| i + page),
            Step::First => 0,
            Step::Last => self.list_len().saturating_sub(1),
        }
    }

    fn select_prev(&mut self, _: &SelectPrev, w: &mut Window, cx: &mut Context<Self>) {
        if self.text_key_vertical(-1, false, cx) {
            return;
        }
        self.cancel_typeahead();
        // Quick Look on a shelf item: ↑ shows the shelf's previous file, the folder shown staying
        // as it is.
        if self.look_shelf_step(false, cx) {
            return;
        }
        if self.search_move(Step::Prev, w, cx) {
            return;
        }
        self.select_index(self.target(Step::Prev, w), cx);
    }
    fn select_next(&mut self, _: &SelectNext, w: &mut Window, cx: &mut Context<Self>) {
        if self.text_key_vertical(1, false, cx) {
            return;
        }
        self.cancel_typeahead();
        if self.look_shelf_step(true, cx) {
            return;
        }
        if self.search_move(Step::Next, w, cx) {
            return;
        }
        self.select_index(self.target(Step::Next, w), cx);
    }
    fn select_page_up(&mut self, _: &SelectPageUp, w: &mut Window, cx: &mut Context<Self>) {
        if self.text_key_page(false, false, cx) {
            return;
        }
        self.cancel_typeahead();
        if self.turn_pdf_page(preview::PageTurn::Prev, cx) || self.search_move(Step::PageUp, w, cx)
        {
            return;
        }
        self.select_index(self.target(Step::PageUp, w), cx);
    }
    fn select_page_down(&mut self, _: &SelectPageDown, w: &mut Window, cx: &mut Context<Self>) {
        if self.text_key_page(true, false, cx) {
            return;
        }
        self.cancel_typeahead();
        if self.turn_pdf_page(preview::PageTurn::Next, cx)
            || self.search_move(Step::PageDown, w, cx)
        {
            return;
        }
        self.select_index(self.target(Step::PageDown, w), cx);
    }
    fn select_first(&mut self, _: &SelectFirst, w: &mut Window, cx: &mut Context<Self>) {
        if self.text_key_edge(false, false, false, cx) {
            return;
        }
        self.cancel_typeahead();
        if self.turn_pdf_page(preview::PageTurn::First, cx) || self.search_move(Step::First, w, cx)
        {
            return;
        }
        self.select_index(self.target(Step::First, w), cx);
    }
    fn select_last(&mut self, _: &SelectLast, w: &mut Window, cx: &mut Context<Self>) {
        if self.text_key_edge(true, false, false, cx) {
            return;
        }
        self.cancel_typeahead();
        if self.turn_pdf_page(preview::PageTurn::Last, cx) || self.search_move(Step::Last, w, cx) {
            return;
        }
        self.select_index(self.target(Step::Last, w), cx);
    }
    fn extend_prev(&mut self, _: &ExtendPrev, w: &mut Window, cx: &mut Context<Self>) {
        if self.text_key_vertical(-1, true, cx) {
            return;
        }
        // Search results with "Similar results" move by list rows, extending from hit to hit.
        if self.search_extend_move(Step::Prev, w, cx) {
            return;
        }
        self.extend_index(self.target(Step::Prev, w), cx);
    }
    fn extend_next(&mut self, _: &ExtendNext, w: &mut Window, cx: &mut Context<Self>) {
        if self.text_key_vertical(1, true, cx) {
            return;
        }
        if self.search_extend_move(Step::Next, w, cx) {
            return;
        }
        self.extend_index(self.target(Step::Next, w), cx);
    }
    fn extend_page_up(&mut self, _: &ExtendPageUp, w: &mut Window, cx: &mut Context<Self>) {
        if self.text_key_page(false, true, cx) {
            return;
        }
        self.extend_index(self.target(Step::PageUp, w), cx);
    }
    fn extend_page_down(&mut self, _: &ExtendPageDown, w: &mut Window, cx: &mut Context<Self>) {
        if self.text_key_page(true, true, cx) {
            return;
        }
        self.extend_index(self.target(Step::PageDown, w), cx);
    }
    fn extend_first(&mut self, _: &ExtendFirst, w: &mut Window, cx: &mut Context<Self>) {
        if self.text_key_edge(false, false, true, cx) {
            return;
        }
        self.extend_index(self.target(Step::First, w), cx);
    }
    fn extend_last(&mut self, _: &ExtendLast, w: &mut Window, cx: &mut Context<Self>) {
        if self.text_key_edge(true, false, true, cx) {
            return;
        }
        self.extend_index(self.target(Step::Last, w), cx);
    }

    fn select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        self.cancel_typeahead();
        // Quick Look's text: Ctrl+A takes the text, not the files.
        if self.text_select_all(cx) {
            return;
        }
        if self.pdf_select_all(cx) {
            return;
        }
        if self.search_mode {
            self.search_select_all();
            cx.notify();
            return;
        }
        if let Some(view) = self.view() {
            self.selection.select_all(&view);
            self.drop_hidden_selection();
            // The selection focuses the first item when nothing was focused (`select_all`), so
            // pick the index cursor up now: F2 needs it before the next refresh.
            self.cursor = self.selection.cursor_index(&view, self.cursor);
            cx.notify();
        }
    }

    fn toggle_cursor(&mut self, _: &ToggleCursor, _: &mut Window, cx: &mut Context<Self>) {
        self.cancel_typeahead();
        if self.search_mode {
            self.search_toggle_cursor();
            cx.notify();
        } else if let (Some(ix), Some(view)) = (self.cursor, self.view()) {
            self.selection.toggle(&view, ix);
            cx.notify();
        }
    }

    /// Esc: closes what is on top, then clears the filter, then the selection.
    fn escape(&mut self, _: &Escape, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_typeahead();
        // A menu over Quick Look closes first: the card stays, as a press beside a menu leaves it.
        if self.close_image_copy_menu(cx) {
            return;
        }
        if self.close_video_rate_menu(cx) {
            return;
        }
        // Fullscreen, then theater: Esc gives the window back before it gives up Quick Look.
        if self.unwind_look_mode(window, cx) {
            return;
        }
        // A fullscreen another tab's preview left behind: Esc is the way out of it too.
        if window.is_fullscreen() {
            window.toggle_fullscreen();
            return;
        }
        if self.close_view_options(cx) || self.close_sort_options(cx) {
            return;
        }
        if self.pdf_find.is_some() {
            self.close_pdf_find(window, cx);
            return;
        }
        if self.text_find.is_some() {
            self.close_text_find(window, cx);
            return;
        }
        // Quick Look's text: Esc leaves the caret behind, then the selection, then the card.
        if self.text_key_escape(cx) {
            return;
        }
        // A PDF text selection is the first thing Esc clears; the next Esc closes Quick Look.
        // The contents panel, when open, goes before the selection.
        if self.close_pdf_outline(cx) || self.clear_pdf_selection(cx) {
            return;
        }
        if self.quick_look {
            self.toggle_quick_look(window, cx);
            return;
        }
        if !self.query.is_empty() || self.search_mode {
            self.reset_filter(cx);
            self.resolve_cursor();
        } else {
            self.selection.clear();
        }
        cx.notify();
    }

    /// Ctrl+E: edit Quick Look's text in place, or stop typing in it (the buffer stays until the
    /// card closes or the edit is saved).
    fn on_text_edit(&mut self, _: &TextEdit, _window: &mut Window, cx: &mut Context<Self>) {
        if !self.text_toggle_edit(cx) {
            cx.propagate();
        }
    }

    /// Ctrl+S: write the edit buffer back to the file.
    fn on_text_save(&mut self, _: &TextSave, _: &mut Window, cx: &mut Context<Self>) {
        if !self.text_save(cx) {
            cx.propagate();
        }
    }

    fn on_text_undo(&mut self, _: &TextUndo, _: &mut Window, cx: &mut Context<Self>) {
        if !self.text_undo(false, cx) {
            cx.propagate();
        }
    }

    fn on_text_redo(&mut self, _: &TextRedo, _: &mut Window, cx: &mut Context<Self>) {
        if !self.text_undo(true, cx) {
            cx.propagate();
        }
    }

    fn open_selected(&mut self, _: &OpenSelected, _: &mut Window, cx: &mut Context<Self>) {
        // Editing Quick Look's text: Enter starts a new line.
        if self.text_insert("\n", cx) {
            return;
        }
        // "Similar results" isn't an item: Enter opens or closes them.
        if self.search_mode && self.similar_focused() {
            self.toggle_similar(cx);
            return;
        }
        if let Some(ix) = self.current_cursor() {
            self.open_index(ix, cx);
        }
    }

    /// Ctrl+Enter: opens the folder under the cursor in a new tab.
    fn open_in_new_tab(&mut self, _: &OpenInNewTab, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self.current_cursor()
            && let Some((path, true)) = self.path_at(ix)
        {
            cx.emit(ExplorerEvent::OpenInNewTab {
                path,
                activate: true,
            });
        }
    }

    /// Alt+Enter: the Properties window for the selection (the folder itself when nothing is
    /// selected).
    fn show_properties(&mut self, _: &ShowProperties, _: &mut Window, cx: &mut Context<Self>) {
        let mut targets = self.menu_targets();
        if targets.is_empty()
            && let Some(path) = self.current_path()
        {
            targets.push((path.to_path_buf(), true));
        }
        self.open_properties(targets, cx);
    }

    /// Shift+Enter (search results): goes to the item's folder and selects it.
    fn open_location(&mut self, _: &OpenLocation, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self.search_cursor {
            self.open_hit_location(ix, cx);
        }
    }

    fn search_hit(&self, ix: Option<usize>) -> Option<Arc<SearchHit>> {
        let results = self.search_results.as_ref()?;
        results.hits.get(ix?).cloned()
    }

    /// Full path of list item `ix` and whether it's a folder.
    fn path_at(&self, ix: usize) -> Option<(PathBuf, bool)> {
        if self.search_mode {
            let results = self.search_results.as_ref()?;
            let hit = results.hits.get(ix)?;
            Some((results.root.join(&*hit.rel), hit.entry.is_dir_like()))
        } else {
            let model = self.model.as_ref()?;
            let view = self.view()?;
            let entry = view.get(ix)?;
            Some((model.path.join(&*entry.name), entry.is_dir_like()))
        }
    }

    /// 插件命令上下文：当前目录、选中项绝对路径与调用面（`file-list` / `workspace`）。
    pub(crate) fn plugin_command_context(
        &self,
        window: &Window,
    ) -> (PathBuf, Vec<PathBuf>, &'static str) {
        let dir = self
            .display_path()
            .map_or_else(PathBuf::new, Path::to_path_buf);
        let selected: Vec<PathBuf> = self
            .selection
            .names()
            .map(|name| dir.join(name.as_ref()))
            .collect();
        let surface = if self.list_focus.is_focused(window) {
            "file-list"
        } else {
            "workspace"
        };
        (dir, selected, surface)
    }

    /// On the computer search page, the folder the highlighted result is in (a folder's own
    /// path): the path bar follows the selection there. `None` elsewhere or with nothing
    /// highlighted, so the bar keeps showing the folder shown.
    pub(crate) fn selected_result_dir(&self) -> Option<PathBuf> {
        if !self.computer_page {
            return None;
        }
        let (path, is_dir) = self.current_cursor().and_then(|ix| self.path_at(ix))?;
        Some(if is_dir {
            path
        } else {
            path.parent()
                .map_or_else(|| path.clone(), Path::to_path_buf)
        })
    }

    /// What the path bar shows: on the computer search page the selected result's folder,
    /// otherwise the folder shown.
    pub(crate) fn path_bar_dir(&self) -> Option<PathBuf> {
        self.selected_result_dir()
            .or_else(|| self.display_path().map(Path::to_path_buf))
    }

    fn open_index(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some((path, is_dir)) = self.path_at(ix) else {
            return;
        };
        if is_dir {
            self.navigate(path, NavKind::New, cx);
        } else {
            self.open_file(path, cx);
        }
    }

    /// Opens with the default app, in this view's sort order (Photos steps through the folder in
    /// it). ShellExecuteExW loads third-party shell extensions, so it runs on a dedicated STA
    /// thread. Shortcuts (`.lnk`) to folders open in Arke instead of Explorer.
    fn open_file(&self, path: PathBuf, cx: &mut App) {
        // Opened files rank first among same-name results in "This PC" search.
        crate::search_history::SearchHistory::record(&path, false, cx);
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        let shortcut = path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("lnk"));
        let sort = self.sort;
        spawn_thread("shell-open", move || {
            if shortcut && let Some((target, true)) = shell.shortcut_target(&path) {
                let _ = tx.send(AppEvent::OpenFolder(target));
                return;
            }
            if let Err(error) = shell.open(&path, Some(sort)) {
                let _ = tx.send(AppEvent::OpenFailed { path, error });
            }
        });
    }

    fn on_row_mouse_down(
        &mut self,
        ix: usize,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_typeahead();
        // The list is what the click is for again: a shelf item's card gives way to it, and the
        // render that follows previews the row (the Quick Look stays open on it).
        self.look_shelf = None;
        let list_was_focused = self.list_focus.is_focused(window);
        let on_name = self.name_pressed.take() == Some(ix);
        let on_location = self.take_location_press(ix);
        window.focus(&self.list_focus, cx);
        self.row_pressed = true;
        // A press decides the selection; a pending point-to-select must not undo it.
        self.hover_pick = None;
        let m = event.modifiers;
        self.rename_wait = None;
        self.rename_press = None;
        let alt_props_opened = std::mem::take(&mut self.alt_props_opened);
        // Explorer's slow second click: the item was already the only selection, the list
        // already had focus (the click isn't the one bringing Arke or the list back), and the
        // press is on the name.
        if on_name
            && list_was_focused
            && event.click_count == 1
            && !event.first_mouse
            && !(m.control || m.shift || m.alt || m.platform)
            && !self.search_mode
            && self.renaming.is_none()
            && !crate::prefs::single_click()
            && self.selection.len() == 1
            && let Some(entry) = self.view().and_then(|v| v.get(ix).cloned())
            && self.selection.contains(&entry.name)
        {
            self.rename_press = Some(entry.name);
        }
        if self.search_mode {
            self.search_press(ix, m, event.click_count);
        } else if let Some(view) = self.view() {
            self.click_select = None;
            if press_selection(&mut self.selection, &view, ix, m, event.click_count) {
                self.click_select = Some(ix);
            }
            if m.shift {
                self.drop_hidden_selection();
            }
            self.cursor = Some(ix);
            self.scroll_to_cursor = None;
        }
        // Double-click opens. In single-click mode, opening happens on release (`on_row_click`), so
        // don't open again here: the second click would land on whatever is under the cursor in
        // the new folder. Only the even clicks of a quick run are double-clicks.
        if is_double_click(event.click_count)
            && !m.control
            && !m.shift
            && !crate::prefs::single_click()
        {
            if m.alt {
                // Alt+double-click: Properties of the selection it is in, as in File Explorer
                // (#337). Not again if its first click already opened them (#493).
                if !alt_props_opened {
                    self.open_properties(self.menu_targets(), cx);
                }
            } else if on_location {
                // A search hit's Location: its folder, with it selected (#398).
                self.open_hit_location(ix, cx);
            } else {
                self.open_index(ix, cx);
            }
        }
        // Ctrl+double-click on a folder: a new tab, in the background by default, as Ctrl+click on
        // a link in a browser; Settings can make it come to the front instead (#291). Shift opens
        // it the other way round either way. Ctrl+click alone selects, as in File Explorer.
        if is_double_click(event.click_count)
            && m.control
            && let Some((path, true)) = self.path_at(ix)
        {
            let in_front = SettingsStore::global(cx)
                .read(cx)
                .settings
                .ctrl_double_click
                == CtrlDoubleClickTab::Foreground;
            cx.emit(ExplorerEvent::OpenInNewTab {
                path,
                activate: in_front != m.shift,
            });
        }
        cx.notify();
    }

    /// The press on the selected item's name was released without a drag: rename once the
    /// double-click time has passed with no other click or key (#89).
    pub(super) fn on_row_released(
        &mut self,
        ix: usize,
        event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(name) = self.rename_press.take() else {
            return;
        };
        if event.click_count() != 1
            || self
                .view()
                .and_then(|v| v.get(ix).map(|e| Arc::clone(&e.name)))
                .is_none_or(|n| n != name)
        {
            return;
        }
        let wait = crate::win::double_click_time();
        self.rename_wait = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.rename_wait = None;
                // Search results can't be renamed; a search may have started meanwhile.
                if this.renaming.is_none()
                    && !this.search_mode
                    && this.list_focus.is_focused(window)
                    && this.selection.len() == 1
                    && this.selection.contains(&name)
                {
                    this.start_rename(name, window, cx);
                }
            });
        }));
    }

    /// Single-click mode (point to select, as in File Explorer): the pointer moved over item `ix`.
    /// Starts the hover timer unless the item already waits for it or the move is a drag, a
    /// press, a modifier chord, or a finger or pen (#46).
    pub(super) fn on_row_pointer_move(
        &mut self,
        ix: usize,
        event: &gpui::MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let m = event.modifiers;
        if !crate::prefs::point_to_select()
            || event.pressed_button.is_some()
            || m.control
            || m.shift
            || m.alt
            || m.platform
            || self.search_mode
            || self.renaming.is_some()
            || self.marquee.is_some()
            || cx.has_active_drag()
            || crate::win::pointer_is_touch_or_pen()
        {
            // Not a resting pointer: whatever was pending is off.
            self.hover_pick = None;
            return;
        }
        let Some(name) = self
            .view()
            .and_then(|v| v.get(ix).map(|e| Arc::clone(&e.name)))
        else {
            return;
        };
        if self
            .hover_pick
            .as_ref()
            .is_some_and(|(pending, n, _)| *pending == ix && *n == name)
        {
            return;
        }
        let wait = crate::win::mouse_hover_time();
        let task = cx.spawn_in(window, {
            let name = Arc::clone(&name);
            async move |this, cx| {
                cx.background_executor().timer(wait).await;
                let _ = this.update_in(cx, |this, window, cx| {
                    this.hover_pick = None;
                    this.pick_hovered(ix, &name, window, cx);
                });
            }
        });
        self.hover_pick = Some((ix, name, task));
    }

    /// The pointer left item `ix`: its pending selection is off.
    pub(super) fn on_row_pointer_left(&mut self, ix: usize) {
        if self.hover_pick.as_ref().is_some_and(|(p, _, _)| *p == ix) {
            self.hover_pick = None;
        }
    }

    /// The hover time passed on item `ix` (still `name`): selects only it and moves the keyboard
    /// cursor there, so Shift+arrows extend from it. Checked again here because the buttons, keys
    /// and list can change while the timer runs.
    fn pick_hovered(&mut self, ix: usize, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let m = window.modifiers();
        if !crate::prefs::point_to_select()
            || m.control
            || m.shift
            || m.alt
            || m.platform
            || self.search_mode
            || self.renaming.is_some()
            || self.marquee.is_some()
            || cx.has_active_drag()
        {
            return;
        }
        let Some(view) = self.view() else { return };
        if view.get(ix).is_none_or(|e| &*e.name != name) {
            return;
        }
        self.cancel_typeahead();
        if self.selection.len() == 1 && self.selection.contains(name) && self.cursor == Some(ix) {
            return;
        }
        self.selection.select_only(&view, ix);
        self.cursor = Some(ix);
        self.click_select = None;
        cx.notify();
    }

    /// Records a press on an item's name; the item's own press handler runs next.
    pub(super) const fn on_name_pressed(&mut self, ix: usize) {
        self.name_pressed = Some(ix);
    }

    /// Single-click mode: opens on release if there was no drag and no Ctrl/Shift. Every click of
    /// a quick run opens (counts 1, 2, 3...), as in File Explorer, so clicking where a folder's
    /// only subfolder shows goes down a level per click. Returns whether the click was handled.
    pub(super) fn on_row_click(
        &mut self,
        ix: usize,
        event: &gpui::ClickEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        let m = event.modifiers();
        let previous = self.last_click_open.take();
        if crate::prefs::single_click()
            && m.alt
            && !m.control
            && !m.shift
            && self.renaming.is_none()
        {
            // Alt+click: Properties of the selection the press made, not opening it, as in File
            // Explorer. Its double-click is two clicks, and the first one already opened the
            // window (#493).
            if !is_double_click(event.click_count()) {
                self.click_select = None;
                self.alt_props_opened = true;
                self.open_properties(self.menu_targets(), cx);
            }
            return true;
        }
        if !crate::prefs::single_click() || m.control || m.shift || m.alt || self.renaming.is_some()
        {
            return false;
        }
        self.click_select = None;
        let here = (
            self.path_at(ix).map(|(path, _)| path),
            self.current_path().map(Path::to_path_buf),
        );
        if event.click_count() > 1
            && let (Some(item), folder) = &here
            && previous.as_ref() == Some(&(item.clone(), folder.clone()))
        {
            // Still on what the run's previous click opened, in the same folder: don't open it
            // again.
            self.last_click_open = previous;
            return true;
        }
        if self.take_location_click(ix) {
            self.open_hit_location(ix, cx);
        } else {
            self.open_index(ix, cx);
        }
        self.last_click_open = here.0.map(|item| (item, here.1));
        true
    }

    /// A click without a drag inside a multi-selection: only item `ix` stays selected.
    pub(super) fn narrow_selection_to(&mut self, ix: usize) {
        if self.search_mode {
            self.search_select_only(ix);
        } else if let Some(view) = self.view() {
            self.selection.select_only(&view, ix);
        }
    }

    fn on_row_middle_down(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.cancel_typeahead();
        if let Some((path, true)) = self.path_at(ix) {
            cx.emit(ExplorerEvent::OpenInNewTab {
                path,
                activate: false,
            });
        }
    }

    /// Type-to-select in the list. Disabled while filtering or searching, where keys go to the
    /// filter box.
    fn on_list_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Only when the list itself has focus; the rename input in the list takes its own keys.
        if !self.list_focus.is_focused(window) {
            return;
        }
        // A key between the clicks and the rename: no rename (#89).
        self.rename_wait = None;
        let ks = &event.keystroke;
        // Editing Quick Look's text: the keys the list binds elsewhere were handled by their
        // actions (Enter, Backspace, Home/End, arrows, Esc); here are the editor's own keys and
        // the typed characters.
        if self.text_editing() {
            self.text_key_edit(ks, cx);
            cx.stop_propagation();
            return;
        }
        if ks.modifiers.control || ks.modifiers.alt || ks.modifiers.platform {
            return;
        }
        let Some(text) = ks.key_char.as_deref() else {
            return;
        };
        if text.is_empty() || text.chars().any(char::is_control) {
            return;
        }
        if text == " " && self.search_mode && self.similar_focused() {
            self.toggle_similar(cx);
            cx.stop_propagation();
            return;
        }
        if text == " " && !self.typeahead.is_typing(Instant::now()) {
            self.cancel_typeahead();
            self.space_preview(window, cx);
            cx.stop_propagation();
            return;
        }
        // A video playing in Quick Look takes its keys before typeahead can see them.
        if self.look_video_key(text, window, cx) {
            cx.stop_propagation();
            return;
        }
        if self.search_mode || self.is_filtering() {
            return;
        }
        self.type_to_select(text, Instant::now(), cx);
        cx.stop_propagation();
    }

    /// The keys a video playing in Quick Look takes: P/K (play, pause, replay), M (mute), L
    /// (loop), T/F (theater, fullscreen), . and , (one frame at a time) and [ / ] (speed).
    /// Returns whether `text` was one of them.
    fn look_video_key(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.quick_look || !self.has_active_video_preview() {
            return false;
        }
        if text.eq_ignore_ascii_case("p") || text.eq_ignore_ascii_case("k") {
            self.toggle_video_playback(cx);
            return true;
        }
        if text.eq_ignore_ascii_case("m") {
            self.toggle_video_mute(cx);
            return true;
        }
        if text.eq_ignore_ascii_case("l") {
            self.toggle_video_loop(cx);
            return true;
        }
        if text.eq_ignore_ascii_case("t") {
            self.toggle_look_theater(window, cx);
            return true;
        }
        if text.eq_ignore_ascii_case("f") {
            self.toggle_look_fullscreen(window, cx);
            return true;
        }
        if text == "." {
            self.step_video_frame(true, cx);
            return true;
        }
        if text == "," {
            self.step_video_frame(false, cx);
            return true;
        }
        if text == "[" {
            self.step_video_rate(false, cx);
            return true;
        }
        if text == "]" {
            self.step_video_rate(true, cx);
            return true;
        }
        false
    }

    /// The video keys when focus is elsewhere in the pane's key context (a toolbar button, a
    /// non-text control in the title row). The list handles them itself; text fields keep their
    /// typed characters.
    fn on_root_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.list_focus.is_focused(window) {
            return;
        }
        if !self.quick_look || !self.has_active_video_preview() {
            return;
        }
        if self.text_editing()
            || self.renaming.is_some()
            || self.editing_path
            || self.text_find.is_some()
            || self.pdf_find.is_some()
            || self.search_box_state(window, cx) == layout::SearchBox::Typing
        {
            return;
        }
        let ks = &event.keystroke;
        if ks.modifiers.control || ks.modifiers.alt || ks.modifiers.platform {
            return;
        }
        let Some(text) = ks.key_char.as_deref() else {
            return;
        };
        if text.is_empty() || text.chars().any(char::is_control) {
            return;
        }
        if self.look_video_key(text, window, cx) {
            cx.stop_propagation();
        }
    }

    // Snapshot retries also use select_index; only manual action entry points reset input.
    fn cancel_typeahead(&mut self) {
        self.pending_typeahead = None;
        self.typeahead.reset();
    }

    fn type_to_select(&mut self, text: &str, now: Instant, cx: &mut Context<Self>) {
        self.pending_typeahead = None;
        self.typeahead.push(text, now);
        let generation = self.dir_service.current_gen();
        let Some(path) = self.display_path().map(Path::to_path_buf) else {
            return;
        };
        // Before this generation's first snapshot, the view still belongs to the old request.
        let model = self
            .model
            .as_ref()
            .filter(|m| m.generation == generation && m.path == path);
        let loading = self.pending.is_some() || model.is_some_and(|m| !m.complete);
        let list = model.and_then(|_| self.view());
        let anchor = list
            .as_ref()
            .and_then(|v| self.cursor.and_then(|i| v.get(i)))
            .map(|entry| Arc::clone(&entry.name));
        if let Some(ix) = list
            .as_ref()
            .and_then(|v| self.typeahead.find(v, self.cursor))
        {
            self.select_index(ix, cx);
        } else if loading && self.listing_failure.is_none() {
            self.pending_typeahead = Some(PendingTypeAhead {
                generation,
                path,
                matching: self.typeahead.clone(),
                anchor,
            });
        }
    }

    // Only real keys reset the grouping clock; late snapshots still match unresolved input.
    fn retry_typeahead(&mut self, complete: bool, cx: &mut Context<Self>) {
        let Some(intent) = self.pending_typeahead.as_ref() else {
            return;
        };
        if self
            .model
            .as_ref()
            .is_none_or(|m| m.generation != intent.generation || m.path != intent.path)
            || self.dir_service.current_gen() != intent.generation
        {
            return;
        }
        let found = self.view().and_then(|view| {
            let anchor = intent
                .anchor
                .as_ref()
                .and_then(|name| view.iter().position(|e| e.name == *name));
            intent.matching.find(&view, anchor)
        });
        if let Some(ix) = found {
            self.pending_typeahead = None;
            self.select_index(ix, cx);
        } else if complete {
            self.pending_typeahead = None;
        }
    }

    #[cfg(test)]
    pub(crate) fn listing_generation_for_test(&self) -> Gen {
        self.dir_service.current_gen()
    }

    #[cfg(test)]
    pub(crate) fn handle_io_for_test(&mut self, event: IoEvent, cx: &mut Context<Self>) {
        self.handle_io(event, cx);
    }

    #[cfg(test)]
    pub(crate) fn type_at_for_test(&mut self, text: &str, at: Instant, cx: &mut Context<Self>) {
        self.type_to_select(text, at, cx);
    }

    #[cfg(test)]
    pub(crate) const fn has_pending_typeahead_for_test(&self) -> bool {
        self.pending_typeahead.is_some()
    }

    // ───────────────────────── Path bar ─────────────────────────

    pub(crate) fn focus_path_bar(
        &mut self,
        _: &FocusPathBar,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.start_edit_path(window, cx);
    }

    fn start_edit_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_typeahead();
        // What the bar shows: on the computer search page, the selected result's folder.
        let text = self
            .path_bar_dir()
            .map_or_default(|p| p.display().to_string());
        self.editing_path = true;
        self.path_entry.clone_from(&text);
        self.path_input.update(cx, |input, cx| {
            input.set_text(text, cx);
            input.select_all_text(cx);
        });
        let focus = self.path_input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        cx.notify();
    }

    /// Click elsewhere (empty title bar, sidebar): end path editing without navigating, and release
    /// filter box focus back to the list, same as clicking the content. The filter text stays.
    /// The path bar or the search box, when the keyboard is in one of them.
    pub(crate) fn typing_in(&self, window: &Window, cx: &App) -> Option<TypingIn> {
        if self.editing_path && self.path_input.read(cx).focus_handle(cx).is_focused(window) {
            Some(TypingIn::PathBar)
        } else if self
            .filter_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window)
        {
            Some(TypingIn::Search)
        } else {
            None
        }
    }

    /// The search panel under the box has the keyboard.
    pub(crate) fn panel_held(&self, window: &Window) -> bool {
        self.panel_focus.is_focused(window)
    }

    /// Something over the list owns Tab: Quick Look, or an open menu or rename.
    pub(crate) const fn list_keeps_tab(&self) -> bool {
        self.quick_look || self.context_menu.is_some() || self.renaming.is_some()
    }

    pub(crate) fn cancel_path_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing_path {
            self.stop_edit_path(window, cx);
        }
        if self
            .filter_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window)
        {
            window.focus(&self.list_focus, cx);
            cx.notify();
        }
    }

    fn stop_edit_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editing_path = false;
        self.clear_suggestions();
        window.focus(&self.list_focus, cx);
        cx.notify();
    }

    fn confirm_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // An autocomplete item was picked with the arrow keys: go there.
        if let Some(target) = self.chosen_suggestion() {
            self.stop_edit_path(window, cx);
            self.navigate(target, NavKind::New, cx);
            return;
        }
        let text = self.path_input.read(cx).text().to_owned();
        self.stop_edit_path(window, cx);
        // Not a path (cmd, powershell, wt, `code .`, ...): run it in the current folder, like
        // Explorer.
        if let Some(command) = self.command_in_path_bar(&text) {
            self.run_in_current_folder(command, cx);
            return;
        }
        let expanded = self.services.shell.expand_env(&text);
        let base = self
            .display_path()
            .map_or_else(|| PathBuf::from("C:\\"), Path::to_path_buf);
        if let Some(target) = arke_core::path::resolve_input(&base, &expanded) {
            // Typed in a pinned tab: it may be a file, which shouldn't get a tab of its own.
            if self.locked_elsewhere(&target) {
                self.locked_nav(target, Vec::new(), cx);
            } else {
                self.navigate(target, NavKind::New, cx);
            }
        }
    }

    /// The path bar holds a command rather than a path: the first word doesn't look like a path (no
    /// `\`, `/`, `:`, `%`, `~`, no leading `.`) and no subfolder here has that name.
    fn command_in_path_bar(&self, text: &str) -> Option<String> {
        // A path pasted from "Copy as path" comes in quotes; it's still a path.
        let text = arke_core::path::unquote(text);
        let first = text.split_whitespace().next()?;
        // A quoted first word is a full program path with spaces; run it as a command.
        let pathy = !first.starts_with('"')
            && (first.contains(['\\', '/', ':', '%', '~']) || first.starts_with('.'));
        if pathy {
            return None;
        }
        let folder_named = self.model.as_ref().is_some_and(|m| {
            m.entries
                .iter()
                .any(|e| e.is_dir_like() && e.name.eq_ignore_ascii_case(text))
        });
        (!folder_named).then(|| text.to_string())
    }

    fn run_in_current_folder(&mut self, command: String, cx: &mut Context<Self>) {
        let Some(dir) = self.current_path().map(Path::to_path_buf) else {
            return;
        };
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        spawn_thread("run-command", move || {
            if let Err(e) = shell.run_in(&command, &dir) {
                let program = command
                    .split_whitespace()
                    .next()
                    .unwrap_or_default()
                    .to_string();
                let _ = tx.send(AppEvent::Notice(Err(t!(
                    "error.command_failed",
                    name = program,
                    error = e
                )
                .into_owned())));
            }
        });
        cx.notify();
    }

    /// Whether items in `dir` may be read for thumbnails and exe icons: yes on local disks, on
    /// network
    /// locations only if the setting is on. Folder sizes ignore this and are never computed on
    /// network locations.
    pub(super) fn media_ok(&self, dir: &Path, cx: &mut Context<Self>) -> bool {
        // Thumbnails and file icons would download every file from the server.
        if arke_core::remote::is_remote(dir) {
            return false;
        }
        let network = self.network_thumbnails;
        self.media.update(cx, |m, _| {
            m.media_allowed(dir) || (network && m.known_remote(dir))
        })
    }

    // ───────────────────────── Per frame ─────────────────────────

    /// Takes the window's start timing: this pane is the one its first frame shows.
    pub(crate) const fn time_start(&mut self, clock: StartClock) {
        if self.metrics.first_frame.is_none() {
            self.metrics.clock = clock;
        }
    }

    fn on_frame(&mut self, window: &mut Window, cx: &App) {
        let since_start = self.started_at.elapsed();
        let ms = |d: Duration| d.as_secs_f64() * 1e3;
        if self.metrics.first_frame.is_none() {
            self.metrics.first_frame = Some(since_start);
            self.metrics.timed_listing = self
                .pending
                .as_ref()
                .map(|p| p.generation)
                .or_else(|| self.model.as_ref().map(|m| m.generation));
            if let StartClock::Cold(at) | StartClock::Request(at) = self.metrics.clock {
                self.metrics.clock_first_frame = Some(at.elapsed());
            }
            if let StartClock::Cold(at) = self.metrics.clock {
                log::info!("cold start: first frame {:.1} ms", ms(at.elapsed()));
            }
        }
        let listing_ready = self.metrics.listing_ready && self.metrics.first_listing.is_none();
        if listing_ready {
            self.metrics.first_listing = Some(since_start);
            match self.metrics.clock {
                StartClock::Cold(at) => log::info!(
                    "cold start: first full listing {:.1} ms ({} items)",
                    ms(at.elapsed()),
                    self.entry_count()
                ),
                StartClock::Request(at) => log::info!(
                    "opened on request: first frame {:.1} ms, first full listing {:.1} ms ({} items)",
                    self.metrics.clock_first_frame.map_or(-1.0, ms),
                    ms(at.elapsed()),
                    self.entry_count()
                ),
                StartClock::Untimed => {}
            }
        }

        // Scroll metrics count rows; a grid row holds several items.
        let count = if self.grid_active() {
            self.entry_count().div_ceil(self.grid_cols.max(1))
        } else {
            self.entry_count()
        };
        let ready = self.metrics.first_listing.is_some();
        let Some(bench) = self.bench.as_mut() else {
            return;
        };
        match bench.on_frame(ready, count) {
            BenchStep::Continue => {}
            BenchStep::ScrollTo(row) => self.scroll.scroll_to_item_strict(row, ScrollStrategy::Top),
            BenchStep::Finish => {
                let header = format!(
                    "{}
media_loaded: {}",
                    self.bench_header(),
                    self.media.read(cx).loaded_count()
                );
                if let Some(bench) = &self.bench {
                    bench.write_report(&header);
                }
                // Close only this window. In background mode the process stays; otherwise closing
                // the last window exits.
                window.remove_window();
            }
        }
        window.request_animation_frame();
    }

    fn bench_header(&self) -> String {
        let ms = |d: Option<Duration>| d.map_or(-1.0, |d| d.as_secs_f64() * 1e3);
        // Wall clock (Unix ms) so external scripts can compare Arke and other file managers on the
        // same scale.
        let now_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        let elapsed = self.started_at.elapsed();
        let unix_ms = |d: Option<Duration>| {
            d.map_or(-1.0, |d| {
                (now_unix.saturating_sub(elapsed.saturating_sub(d))).as_secs_f64() * 1e3
            })
        };
        let timing = self.last_timing.unwrap_or_default();
        format!(
            "== arke bench {}\npath: {}\nentries: {}\nfirst_frame_ms: {:.1}\nfirst_listing_ms: {:.1}\nlist_enumerate_ms: {:.1}\nlist_sort_ms: {:.1}\nlist_total_ms: {:.1}\nfirst_frame_unix_ms: {:.1}\nfirst_listing_unix_ms: {:.1}",
            crate::build_info::VERSION,
            self.current_path()
                .map_or_default(|p| p.display().to_string()),
            self.entry_count(),
            ms(self.metrics.first_frame),
            ms(self.metrics.first_listing),
            timing.enumerate.as_secs_f64() * 1e3,
            timing.sort.as_secs_f64() * 1e3,
            timing.total.as_secs_f64() * 1e3,
            unix_ms(self.metrics.first_frame),
            unix_ms(self.metrics.first_listing),
        )
    }
}

#[derive(Clone, Copy)]
enum Step {
    Prev,
    Next,
    Left,
    Right,
    PageUp,
    PageDown,
    First,
    Last,
}

impl Focusable for Explorer {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.list_focus.clone()
    }
}

impl Drop for Explorer {
    fn drop(&mut self) {
        self.cancel_typeahead();
        self.dir_service.cancel();
        self.search.stop();
    }
}

/// Whether two paths are the same folder: local ones ignoring case and separators, remote URLs
/// exactly (a server may tell `Docs` from `docs`).
pub(crate) fn same_folder(a: &Path, b: &Path) -> bool {
    if arke_core::remote::is_remote(a) || arke_core::remote::is_remote(b) {
        arke_core::remote::canonical(a.to_path_buf())
            == arke_core::remote::canonical(b.to_path_buf())
    } else {
        arke_core::takeover::same_path(a, b)
    }
}

/// Tab title for a path: its last component, the share name of a UNC root
/// (`\\wsl.localhost\Ubuntu` -> `Ubuntu`), or the whole path for drive roots.
fn tab_title_for(path: &Path) -> String {
    if let Some(name) = path.file_name() {
        return name.to_string_lossy().into_owned();
    }
    if let Some(std::path::Component::Prefix(prefix)) = path.components().next()
        && let std::path::Prefix::UNC(_, share) | std::path::Prefix::VerbatimUNC(_, share) =
            prefix.kind()
    {
        return share.to_string_lossy().into_owned();
    }
    path.display().to_string()
}

/// The item in `dir` on the way to `inner`: going up or back to any ancestor selects the folder
/// you came from, as in File Explorer (#7). Paths compare ignoring case, like Windows does.
fn child_toward(dir: &Path, inner: &Path) -> Option<Arc<str>> {
    if inner.parent() == Some(dir) {
        return inner
            .file_name()
            .map(|n| Arc::from(n.to_string_lossy().as_ref()));
    }
    if !arke_core::takeover::within(inner, dir) || arke_core::takeover::same_path(inner, dir) {
        return None;
    }
    let dir = dir.to_string_lossy();
    let inner = inner.to_string_lossy();
    let rest = inner
        .get(dir.trim_end_matches('\\').len()..)?
        .trim_start_matches('\\');
    rest.split('\\')
        .next()
        .filter(|name| !name.is_empty())
        .map(Arc::from)
}

#[cfg(test)]
mod tab_title_tests {
    use super::tab_title_for;
    use std::path::Path;

    #[test]
    fn tab_titles_name_the_folder_share_or_drive() {
        assert_eq!(tab_title_for(Path::new(r"C:\Users\me")), "me");
        assert_eq!(tab_title_for(Path::new(r"C:\")), r"C:\");
        assert_eq!(
            tab_title_for(Path::new(r"\\wsl.localhost\Ubuntu-24.04")),
            "Ubuntu-24.04"
        );
        assert_eq!(tab_title_for(Path::new(r"\\nas\docs\")), "docs");
        assert_eq!(tab_title_for(Path::new(r"\\nas\docs\2026")), "2026");
    }
}
