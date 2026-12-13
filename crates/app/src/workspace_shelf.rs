//! The shelf in the sidebar (`shelf.rs` holds the items).
//!
//! - The Shelf row is always there: drop files on it (from Arke or Windows) to add them, click it
//!   to show or hide the items. Its menu has "Copy here", "Move here" and "Clear shelf".
//! - The idle auto-lock (`shelf.rs`) folds the group shut in every window: the heading stays and
//!   the padlock row is not left open on an unattended screen.
//! - Each item shows its name and folder; a click goes to it once the double-click time has
//!   passed with no second click, a double click opens Quick Look on a file without leaving the
//!   tab's folder, drag copies it out (Shift moves), the x removes it. Missing items are dimmed.
//! - "Copy here" / "Move here" act on the active tab's folder.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use arke_core::filetype::{FileKind, kind_for_extension};
use gpui::{
    AnimationExt, AnyElement, ClickEvent, Context, ExternalPaths, MouseButton, MouseDownEvent,
    SharedString, Window, div, prelude::*, svg,
};
use rust_i18n::t;

use super::Workspace;
use super::sidebar::{SidebarAction, tooltip_text};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::explorer::{DragPreview, DraggedFiles, ShelfDrag, kind_icon};
use crate::settings::SettingsStore;
use crate::shelf::{ShelfItem, ShelfStore};
use crate::theme;

/// Icon kind for a shelf item, from what the shelf recorded (no disk access).
fn item_kind(item: &ShelfItem) -> FileKind {
    if item.is_dir {
        return FileKind::Folder;
    }
    item.path
        .extension()
        .and_then(|e| e.to_str())
        .map_or(FileKind::Other, |e| {
            kind_for_extension(&e.to_ascii_lowercase())
        })
}

fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

/// The folder an item is in, by name (a drive root keeps its full name, `D:\`).
fn folder_name(path: &Path) -> String {
    path.parent().map_or_default(file_name)
}

/// A small text button under the shelf's row (its actions, and the locked shelf's way in).
fn shelf_text_button(id: &'static str, label: String) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .a11y_button(label.clone())
        .h(theme::s_24())
        .px(theme::s_8())
        .flex()
        .flex_none()
        .items_center()
        .rounded(theme::r_4())
        .text_size(theme::fs_12())
        .cursor_pointer()
        .text_color(theme::text_muted())
        .hover(|s| s.bg(theme::wash_strong()).text_color(theme::text()))
        .child(label)
}

impl Workspace {
    /// Where "Copy here" and "Move here" go: the active tab's folder, unless a page (Settings,
    /// Recycle Bin, Home) covers it.
    pub(super) fn shelf_destination(&self, cx: &gpui::App) -> Option<PathBuf> {
        let view = self.active_view();
        if self.page_title(view.entity_id()).is_some() {
            return None;
        }
        view.read(cx).current_path().map(Path::to_path_buf)
    }

    /// Runs a shelf action from the sidebar menu or buttons.
    pub(super) fn run_shelf_action(
        &mut self,
        action: &SidebarAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::shelf_lock::ShelfLockMode;
        // A menu action ends a pending click reveal; Preview / Reveal start their own path.
        self.cancel_shelf_click();
        // Sealed: nothing of the shelf is reachable, however the action came in.
        let locked = ShelfStore::global(cx).read(cx).locked();
        match action {
            SidebarAction::ShelfToHere { is_move } => {
                if locked || self.shelf_destination(cx).is_none() {
                    return;
                }
                let is_move = *is_move;
                self.active_view()
                    .update(cx, |e, cx| e.shelf_to_here(is_move, cx));
            }
            SidebarAction::ShelfClear => {
                if !locked {
                    ShelfStore::global(cx).update(cx, ShelfStore::clear);
                }
            }
            SidebarAction::ShelfRemove(path) => {
                if !locked {
                    ShelfStore::global(cx).update(cx, |s, cx| s.remove(path, cx));
                }
            }
            SidebarAction::ShelfReveal(path) => {
                if !locked {
                    self.reveal_from_shelf(path.clone(), window, cx);
                }
            }
            SidebarAction::ShelfPreview(path) => {
                if !locked {
                    self.preview_from_shelf(path.clone(), window, cx);
                }
            }
            SidebarAction::ShelfUnlock => self.open_shelf_lock(
                ShelfLockMode::Unlock {
                    wrong: false,
                    busy: false,
                },
                window,
                cx,
            ),
            SidebarAction::ShelfLock => ShelfStore::global(cx).update(cx, ShelfStore::lock),
            SidebarAction::ShelfSetPassword => {
                self.open_shelf_lock(ShelfLockMode::Set, window, cx);
            }
            SidebarAction::ShelfChangePassword => {
                self.open_shelf_lock(ShelfLockMode::Change, window, cx);
            }
            SidebarAction::ShelfRemovePassword => {
                self.open_shelf_lock(ShelfLockMode::Remove, window, cx);
            }
            SidebarAction::ShelfResetPassword => {
                self.open_shelf_lock(ShelfLockMode::Reset, window, cx);
            }
            _ => {}
        }
    }

    /// Goes to an item's folder in the active tab and selects it.
    fn reveal_from_shelf(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_shelf_click();
        let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
            return;
        };
        let (parent, name) = (parent.to_path_buf(), name.to_string_lossy().into_owned());
        self.active_view().update(cx, |e, cx| {
            e.navigate_selecting(parent, arke_core::NavKind::New, Some(name.into()), cx);
        });
        self.focus_active(window, cx);
    }

    /// Drops the wait a shelf item's first click started (another click, a navigation, a tab
    /// switch): the reveal must not land after the user has already moved on.
    pub(super) fn cancel_shelf_click(&mut self) {
        self.shelf_click = None;
    }

    /// A click on a shelf item. One click on a file goes to its folder with it selected, but only
    /// once the system's double-click time has passed with no second click: the second click of a
    /// double click previews the file where the tab is instead (`look_shelf_item`), so it must
    /// find the folder shown as it was. A folder (and a missing item) has nothing to preview, so
    /// it reveals on the click, as it always has.
    fn click_shelf_item(
        &mut self,
        path: PathBuf,
        previewable: bool,
        event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let clicks = event.click_count();
        // Every click of a run ends the wait the click before started.
        self.cancel_shelf_click();
        if !previewable || event.is_keyboard() {
            self.reveal_from_shelf(path, window, cx);
            return;
        }
        if crate::press_guard::is_double_click(clicks) {
            // Preview, and no navigation: the tab keeps the folder it shows.
            self.active_view()
                .update(cx, |e, cx| e.look_shelf_item(path, cx));
            self.focus_active(window, cx);
            return;
        }
        if clicks > 1 {
            // The 3rd, 5th... click of a run: a plain click, and the folder is already shown.
            return;
        }
        let wait = crate::win::double_click_time();
        self.shelf_click = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.shelf_click = None;
                this.reveal_from_shelf(path, window, cx);
                cx.notify();
            });
        }));
    }

    /// Opens Quick Look on a shelf item from the sidebar menu ("Preview"), the way a double click
    /// does: the tab keeps the folder it shows.
    pub(super) fn preview_from_shelf(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_shelf_click();
        self.active_view()
            .update(cx, |e, cx| e.look_shelf_item(path, cx));
        self.focus_active(window, cx);
    }

    /// Shows or hides the items; opening rechecks which ones still exist.
    pub(super) fn toggle_shelf(&mut self, cx: &mut Context<Self>) {
        if self.shelf_open {
            self.close_shelf(cx);
            return;
        }
        self.open_shelf(cx);
    }

    /// Opens the group: the rows drop in under the heading, and the recheck finds which items
    /// still exist. Already open, nothing happens; unlocking calls this too.
    pub(super) fn open_shelf(&mut self, cx: &mut Context<Self>) {
        if self.shelf_open {
            return;
        }
        // Opening also ends a pending item click: the rows are about to be drawn.
        self.cancel_shelf_click();
        self.shelf_open = true;
        self.sidebar_ui.shelf_cue.fire();
        let fs = Arc::clone(&self.services.fs);
        ShelfStore::global(cx).update(cx, |s, cx| s.recheck(fs, cx));
        cx.notify();
    }

    /// Folds the items away to the Shelf heading, the chevron turning as for a click; nothing
    /// happens when it is already folded.
    fn close_shelf(&mut self, cx: &mut Context<Self>) {
        if !self.shelf_open {
            return;
        }
        // Closing ends a pending item click: the row it waits for is gone.
        self.cancel_shelf_click();
        self.shelf_open = false;
        self.sidebar_ui.shelf_cue.fire();
        cx.notify();
    }

    /// The shelf's idle auto-lock sealed it while the user was away (the store's count moved):
    /// this window folds the group to its heading, instead of leaving the padlock row open on a
    /// screen nobody is looking at. A manual "Lock now" is a click right there, so its padlock
    /// row stays as the answer to that click.
    pub(super) fn fold_shelf_after_auto_lock(
        &mut self,
        store: &gpui::Entity<ShelfStore>,
        cx: &mut Context<Self>,
    ) {
        let serial = store.read(cx).auto_lock_serial();
        if serial == self.shelf_auto_lock {
            return;
        }
        self.shelf_auto_lock = serial;
        self.close_shelf(cx);
    }

    /// A click on the Shelf row. While it is locked, the settings' gesture decides: clicks below
    /// its count do nothing at all (no open, no hint), and reaching it opens the password dialog
    /// where the row stands instead of the items. Unlocked, with the gesture off, and for the
    /// keyboard or a screen reader, the row opens and closes as it always has.
    fn click_shelf_row(&mut self, event: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        use crate::shelf_lock::ShelfLockMode;
        if !event.is_keyboard() && ShelfStore::global(cx).read(cx).locked() {
            let gesture = SettingsStore::global(cx)
                .read(cx)
                .settings
                .shelf_unlock_gesture;
            if let Some(clicks) = gesture.clicks() {
                if event.click_count() >= clicks {
                    self.open_shelf_lock(
                        ShelfLockMode::Unlock {
                            wrong: false,
                            busy: false,
                        },
                        window,
                        cx,
                    );
                }
                return;
            }
        }
        self.toggle_shelf(cx);
    }

    /// The shelf's menu: sealed, the way in; open, its actions and the password's.
    pub(super) fn shelf_menu(&self, cx: &gpui::App) -> Vec<(SharedString, SidebarAction)> {
        let store = ShelfStore::global_ref(cx);
        if store.is_some_and(ShelfStore::locked) {
            return vec![(
                t!("shelf.unlock").into_owned().into(),
                SidebarAction::ShelfUnlock,
            )];
        }
        let any = store.is_some_and(|s| !s.shelf().present().is_empty());
        let has_password = store.is_some_and(|s| s.lock_config().is_some());
        let mut items = Vec::new();
        if any && self.shelf_destination(cx).is_some() {
            items.push((
                t!("shelf.copy_here").into_owned().into(),
                SidebarAction::ShelfToHere { is_move: false },
            ));
            items.push((
                t!("shelf.move_here").into_owned().into(),
                SidebarAction::ShelfToHere { is_move: true },
            ));
        }
        if store.is_some_and(|s| !s.shelf().is_empty()) {
            items.push((
                t!("shelf.clear").into_owned().into(),
                SidebarAction::ShelfClear,
            ));
        }
        if has_password {
            items.push((
                t!("shelf.lock").into_owned().into(),
                SidebarAction::ShelfLock,
            ));
            items.push((
                t!("shelf.change_password").into_owned().into(),
                SidebarAction::ShelfChangePassword,
            ));
            items.push((
                t!("shelf.remove_password").into_owned().into(),
                SidebarAction::ShelfRemovePassword,
            ));
        } else {
            items.push((
                t!("shelf.lock_setup").into_owned().into(),
                SidebarAction::ShelfSetPassword,
            ));
        }
        items
    }

    /// The labels of the shelf's menu, as its row's right click would show them.
    #[cfg(test)]
    pub(crate) fn shelf_menu_labels_for_test(&self, cx: &gpui::App) -> Vec<String> {
        self.shelf_menu(cx)
            .into_iter()
            .map(|(label, _)| label.to_string())
            .collect()
    }

    /// The Shelf row and, when open, its items and actions.
    #[allow(
        clippy::too_many_lines,
        reason = "The row is one element chain (look, drop target, drag source, menu); split up it reads worse"
    )]
    pub(super) fn render_shelf(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let store = ShelfStore::global(cx);
        let (held, locked) = {
            let store = store.read(cx);
            (store.shelf().clone(), store.locked())
        };
        // Sealed: no item is handed out at all, not even to the header's drag.
        let present: Vec<PathBuf> = if locked { Vec::new() } else { held.present() };
        // The "enter the password" tip explains the single-click shelf; with a double or triple
        // click chosen the user asked for it to stay out of sight.
        let single_click_hint = SettingsStore::global(cx)
            .read(cx)
            .settings
            .shelf_unlock_gesture
            .clicks()
            .is_none();
        let open = self.shelf_open;
        let menu = self.shelf_menu(cx);
        let source = self.active_view().downgrade();
        // Just clicked: the chevron turns and, opening, the items drop in, as in a section.
        let cue = &self.sidebar_ui.shelf_cue;
        let turning = cue.live_at(std::time::Instant::now()).then(|| cue.serial());
        let turn = move |t: f32| {
            gpui::Transformation::rotate(gpui::percentage(if open {
                0.25 * t
            } else {
                0.25 * (1. - t)
            }))
        };
        let glyph = svg()
            .path(Icon::ChevronRight.path())
            .size(theme::icon_sm())
            .text_color(theme::text_subtle());
        let glyph = match turning {
            Some(serial) => glyph
                .with_animation(
                    ("shelf-chev", serial),
                    crate::motion::enter(),
                    move |s, t| s.with_transformation(turn(t)),
                )
                .into_any_element(),
            None => glyph.with_transformation(turn(1.)).into_any_element(),
        };
        let mut header = div()
            .id("shelf-row")
            .debug_selector(|| "shelf-row".to_owned())
            .a11y(gpui::Role::Button, t!("shelf.title"))
            .a11y_open_close(open, cx.entity().downgrade(), |this, _, cx| {
                this.toggle_shelf(cx);
            })
            .relative()
            .h(theme::h_row_side())
            .flex()
            .flex_none()
            .items_center()
            .gap(theme::s_4())
            .pl(theme::s_4())
            .pr(theme::s_8())
            .rounded(theme::r_8())
            .cursor_pointer()
            .hover(|s| s.bg(theme::wash()))
            .child(
                div()
                    .size(theme::s_20())
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .child(glyph),
            )
            .child(
                svg()
                    .path(Icon::Shelf.path())
                    .size(theme::icon())
                    .flex_none()
                    .text_color(theme::text_muted()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .pl(theme::s_4())
                    .child(t!("shelf.title").into_owned()),
            )
            .when(!locked && !held.is_empty(), |d| {
                d.child(
                    div()
                        .flex_none()
                        .text_size(theme::fs_12())
                        .text_color(theme::text_subtle())
                        .child(arke_core::format::format_count(held.len())),
                )
            })
            // Explains itself until it's in use, or why it can't be opened.
            .when(locked && single_click_hint, |d| {
                d.tooltip(tooltip_text(t!("shelf.locked_tip").into_owned()))
            })
            .when(!locked && held.is_empty(), |d| {
                d.tooltip(tooltip_text(t!("shelf.tip").into_owned()))
            })
            .on_click(
                cx.listener(|this, event: &ClickEvent, window, cx| {
                    this.click_shelf_row(event, window, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                    if !menu.is_empty() {
                        this.open_sidebar_menu(e.position, menu.clone(), cx);
                    }
                }),
            )
            // Files dropped here join the shelf; nothing is copied or moved. While locked they
            // are refused (the drag shows no place to drop them).
            .can_drop(move |value, _, _| {
                !locked
                    && value
                        .downcast_ref::<DraggedFiles>()
                        .is_none_or(|d| d.shelf.is_none())
            })
            .drag_over::<DraggedFiles>(|s, _, _, _| {
                s.bg(theme::signal_wash())
                    .border_color(theme::signal_line())
            })
            .drag_over::<ExternalPaths>(|s, _, _, _| s.bg(theme::signal_wash()))
            .on_drop(cx.listener(|this, dragged: &DraggedFiles, _, cx| {
                let items = dragged
                    .source
                    .upgrade()
                    .map_or_default(|e| e.read(cx).drag_items(dragged.ix));
                this.add_to_shelf_from_drop(items, cx);
            }))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                // Virtual files aren't anywhere the shelf could point to.
                if crate::win_virtual_drop::is_virtual(paths.paths()) {
                    return;
                }
                // Windows doesn't say which are folders; the recheck finds out. Files a source
                // extracted to the temp folder for this drop are gone once it returns.
                let (paths, _) = crate::explorer::hold_temp_drop(paths.paths().to_vec());
                let items = paths.into_iter().map(|p| (p, false)).collect();
                this.add_to_shelf_from_drop(items, cx);
            }));
        // The whole shelf drags out from its row, unless it is sealed.
        if !locked && !present.is_empty() {
            let dragged = DraggedFiles {
                source: source.clone(),
                ix: 0,
                shelf: Some(ShelfDrag {
                    kind: match held.items() {
                        [one] => item_kind(one),
                        _ => FileKind::Other,
                    },
                    paths: Arc::new(present),
                }),
            };
            header = header.on_drag(dragged, |dragged, grab, _, cx| {
                let preview = DragPreview::start(dragged, grab, cx);
                cx.new(|_| preview)
            });
        }
        let mut out = vec![header.into_any_element()];
        if !open {
            return out;
        }
        let mut rows = Vec::new();
        if locked {
            rows.push(Self::shelf_locked(single_click_hint, cx));
        } else if held.is_empty() {
            rows.push(
                div()
                    .h(theme::h_row_side())
                    .flex()
                    .flex_none()
                    .items_center()
                    .pl(theme::s_4() + theme::s_20() + theme::s_4())
                    .pr(theme::s_8())
                    .text_size(theme::fs_12())
                    .text_color(theme::text_subtle())
                    .child(t!("shelf.empty").into_owned())
                    .into_any_element(),
            );
        } else {
            for (ix, item) in held.items().iter().enumerate() {
                rows.push(Self::shelf_item_row(ix, item, &source, cx));
            }
            rows.push(self.shelf_actions(&held, cx));
        }
        match self.cue_progress(&self.sidebar_ui.shelf_cue) {
            Some(t) => out.extend(crate::motion::drop_in(rows, t)),
            None => out.extend(rows),
        }
        out
    }

    /// What a locked shelf shows in place of its items: the padlock, how to open it, and the way
    /// out when the password is forgotten. No item name or count is drawn anywhere. `hint`: the
    /// "enter the password" tip, kept out when a double or triple click unlocks.
    fn shelf_locked(hint: bool, cx: &mut Context<Self>) -> AnyElement {
        div()
            .id("shelf-locked")
            .debug_selector(|| "shelf-locked".to_owned())
            .a11y_lazy(gpui::Role::ListItem, || t!("shelf.locked").into_owned())
            .flex()
            .flex_col()
            .flex_none()
            .gap(theme::s_2())
            .pl(theme::s_4() + theme::s_20() + theme::s_4())
            .pr(theme::s_4())
            .pb(theme::s_4())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(theme::s_6())
                    .py(theme::s_4())
                    .text_size(theme::fs_12())
                    .text_color(theme::text_muted())
                    .child(
                        svg()
                            .path(Icon::Lock.path())
                            .size(theme::icon_sm())
                            .flex_none()
                            .text_color(theme::text_muted()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(t!("shelf.locked").into_owned()),
                    ),
            )
            .when(hint, |d| {
                d.tooltip(tooltip_text(t!("shelf.locked_tip").into_owned()))
            })
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(theme::s_2())
                    .child(
                        shelf_text_button("shelf-unlock", t!("shelf.unlock").into_owned())
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.run_shelf_action(&SidebarAction::ShelfUnlock, window, cx);
                            })),
                    )
                    .child(
                        shelf_text_button(
                            "shelf-forgot-password",
                            t!("shelf.forgot_password").into_owned(),
                        )
                        .on_click(cx.listener(
                            |this, _: &ClickEvent, window, cx| {
                                this.run_shelf_action(
                                    &SidebarAction::ShelfResetPassword,
                                    window,
                                    cx,
                                );
                            },
                        )),
                    ),
            )
            .into_any_element()
    }

    /// Files dropped on the Shelf row: add them and say so on the active tab.
    pub(super) fn add_to_shelf_from_drop(
        &mut self,
        items: Vec<(PathBuf, bool)>,
        cx: &mut Context<Self>,
    ) {
        let unknown = items.iter().any(|(_, is_dir)| !is_dir);
        self.active_view()
            .update(cx, |e, cx| e.add_dropped_to_shelf(items, cx));
        if unknown {
            let fs = Arc::clone(&self.services.fs);
            ShelfStore::global(cx).update(cx, |s, cx| s.recheck(fs, cx));
        }
        cx.notify();
    }

    #[allow(
        clippy::too_many_lines,
        reason = "One row's look, drag, menu and remove button, kept together like the tree rows"
    )]
    fn shelf_item_row(
        ix: usize,
        item: &ShelfItem,
        source: &gpui::WeakEntity<crate::explorer::Explorer>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let path = item.path.clone();
        let name = file_name(&path);
        let folder = folder_name(&path);
        let missing = item.missing;
        // A double click previews files only; a folder (or a missing item) has nothing to show.
        let previewable = !missing && !item.is_dir;
        let tip = if missing {
            t!("shelf.missing", path = path.display()).into_owned()
        } else {
            path.display().to_string()
        };
        let group: SharedString = format!("shelf-item-{ix}").into();
        let mut menu = Vec::new();
        if previewable {
            menu.push((
                t!("shelf.preview").into_owned().into(),
                SidebarAction::ShelfPreview(path.clone()),
            ));
        }
        menu.push((
            t!("shelf.show_in_folder").into_owned().into(),
            SidebarAction::ShelfReveal(path.clone()),
        ));
        menu.push((
            t!("shelf.remove").into_owned().into(),
            SidebarAction::ShelfRemove(path.clone()),
        ));
        let remove = path.clone();
        let reveal = path.clone();
        let spoken = (name.clone(), folder.clone(), missing);
        let row = div()
            .id(("shelf-item", ix))
            .debug_selector(move || format!("shelf-item-{ix}"))
            .a11y_lazy(gpui::Role::ListItem, move || {
                let (name, folder, missing) = &spoken;
                let state = if *missing {
                    t!("shelf.missing_short").into_owned()
                } else {
                    String::new()
                };
                crate::a11y::item_label(name, &[folder.as_str(), state.as_str()])
            })
            .group(group.clone())
            .h(theme::h_row_side())
            .flex()
            .flex_none()
            .items_center()
            .gap(theme::s_8())
            // Lines up under the Shelf label, like a tree child.
            .pl(theme::s_4() + theme::s_20() + theme::s_4())
            .pr(theme::s_4())
            .rounded(theme::r_8())
            .cursor_pointer()
            .hover(|s| s.bg(theme::wash()))
            .when(missing, |d| d.opacity(0.5))
            .child(kind_icon(item_kind(item), theme::icon()))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_baseline()
                    .gap(theme::s_6())
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .child(
                        div()
                            .flex_shrink(1.)
                            .min_w_0()
                            .truncate()
                            .when(missing, gpui::Styled::line_through)
                            .child(name),
                    )
                    .child(
                        div()
                            .flex_shrink(2.)
                            .min_w_0()
                            .truncate()
                            .text_size(theme::fs_12())
                            .text_color(theme::text_subtle())
                            .child(if missing {
                                t!("shelf.missing_short").into_owned()
                            } else {
                                folder
                            }),
                    ),
            )
            .child(
                div()
                    .id(("shelf-remove", ix))
                    .a11y_button(t!("shelf.remove"))
                    .size(theme::s_20())
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .rounded(theme::r_4())
                    .invisible()
                    .group_hover(group, gpui::Styled::visible)
                    .hover(|s| s.bg(theme::wash_strong()))
                    .child(
                        svg()
                            .path(Icon::Close.path())
                            .size(theme::icon_sm())
                            .text_color(theme::text_muted()),
                    )
                    .tooltip(tooltip_text(t!("shelf.remove").into_owned()))
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        ShelfStore::global(cx).update(cx, |s, cx| s.remove(&remove, cx));
                    })),
            )
            .tooltip(tooltip_text(tip))
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                // A file's double click previews it where the tab is (the folder it shows stays);
                // one click, or a folder's, goes to the item's folder once no second click came.
                this.click_shelf_item(reveal.clone(), previewable, event, window, cx);
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                    this.open_sidebar_menu(e.position, menu.clone(), cx);
                }),
            );
        if missing {
            return row.into_any_element();
        }
        let dragged = DraggedFiles {
            source: source.clone(),
            ix: 0,
            shelf: Some(ShelfDrag {
                paths: Arc::new(vec![path]),
                kind: item_kind(item),
            }),
        };
        row.on_drag(dragged, |dragged, grab, _, cx| {
            let preview = DragPreview::start(dragged, grab, cx);
            cx.new(|_| preview)
        })
        .into_any_element()
    }

    /// "Copy here", "Move here" and "Clear" under the items.
    fn shelf_actions(&self, held: &crate::shelf::Shelf, cx: &mut Context<Self>) -> AnyElement {
        let target = self.shelf_destination(cx);
        let can = target.is_some() && !held.present().is_empty();
        let here = target.as_deref().map(file_name);
        let button = |id: &'static str, label: String, tip: Option<String>, enabled: bool| {
            let button = if enabled {
                shelf_text_button(id, label)
            } else {
                div()
                    .id(id)
                    .a11y_button(label.clone())
                    .a11y_disabled(true)
                    .h(theme::s_24())
                    .px(theme::s_8())
                    .flex()
                    .flex_none()
                    .items_center()
                    .rounded(theme::r_4())
                    .text_size(theme::fs_12())
                    .text_color(theme::text_disabled())
                    .child(label)
            };
            button.when_some(tip, |d, tip| d.tooltip(tooltip_text(tip)))
        };
        let to_here = |is_move: bool| match &here {
            Some(name) if is_move => t!("shelf.move_to", name = name).into_owned(),
            Some(name) => t!("shelf.copy_to", name = name).into_owned(),
            None => t!("shelf.no_folder").into_owned(),
        };
        div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap(theme::s_2())
            .pl(theme::s_4() + theme::s_20())
            .pb(theme::s_4())
            .child(
                button(
                    "shelf-copy-here",
                    t!("shelf.copy_here").into_owned(),
                    Some(to_here(false)),
                    can,
                )
                .when(can, |d| {
                    d.on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.run_shelf_action(
                            &SidebarAction::ShelfToHere { is_move: false },
                            window,
                            cx,
                        );
                    }))
                }),
            )
            .child(
                button(
                    "shelf-move-here",
                    t!("shelf.move_here").into_owned(),
                    Some(to_here(true)),
                    can,
                )
                .when(can, |d| {
                    d.on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.run_shelf_action(
                            &SidebarAction::ShelfToHere { is_move: true },
                            window,
                            cx,
                        );
                    }))
                }),
            )
            .child(div().flex_1())
            .child(
                button(
                    "shelf-clear",
                    t!("shelf.clear_short").into_owned(),
                    None,
                    true,
                )
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.run_shelf_action(&SidebarAction::ShelfClear, window, cx);
                })),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_folders() {
        assert_eq!(file_name(Path::new(r"C:\a\b.txt")), "b.txt");
        assert_eq!(folder_name(Path::new(r"C:\a\b.txt")), "a");
        assert_eq!(folder_name(Path::new(r"D:\b.txt")), r"D:\");
        let item = ShelfItem {
            path: PathBuf::from(r"C:\a\photo.JPG"),
            is_dir: false,
            missing: false,
        };
        assert_eq!(item_kind(&item), FileKind::Image);
        let dir = ShelfItem {
            is_dir: true,
            ..item
        };
        assert_eq!(item_kind(&dir), FileKind::Folder);
    }
}
