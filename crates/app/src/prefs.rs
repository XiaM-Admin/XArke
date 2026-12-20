//! List display preferences (Sort and view settings): short or full dates, visible columns, their
//! widths and their order, the width the preview pane was dragged to, and the column view's
//! column widths.
//!
//! App-wide like theme and accent: changes are stored here and all windows redraw (`theme::look`
//! bumps). Rows read from here while drawing, so tabs don't each keep a copy.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use gpui::{Pixels, px};
use parking_lot::RwLock;

use crate::settings::Settings;
use crate::theme;

static FULL_DATES: AtomicBool = AtomicBool::new(false);
static SHOW_MODIFIED: AtomicBool = AtomicBool::new(true);
static SHOW_CREATED: AtomicBool = AtomicBool::new(false);
static SHOW_TYPE: AtomicBool = AtomicBool::new(true);
static SHOW_SIZE: AtomicBool = AtomicBool::new(true);
static SHOW_EXTENSION: AtomicBool = AtomicBool::new(false);
static SHOW_ATTRIBUTES: AtomicBool = AtomicBool::new(false);
static SHOW_LINK_TARGET: AtomicBool = AtomicBool::new(false);
static SINGLE_CLICK: AtomicBool = AtomicBool::new(false);
static POINT_TO_SELECT: AtomicBool = AtomicBool::new(true);
/// Dragged column widths (px, 0 = default), in [`Col`] order
static WIDTHS: [AtomicU32; Col::ALL.len()] = [const { AtomicU32::new(0) }; Col::ALL.len()];
/// Dragged width of the search results' Location column (px, 0 = default).
static SEARCH_LOCATION_W: AtomicU32 = AtomicU32::new(0);
/// Dragged preview pane width (px, 0 = automatic).
static PREVIEW_W: AtomicU32 = AtomicU32::new(0);
/// Dragged share of the preview pane's height for its content (thousandths, 0 = automatic).
static PREVIEW_SPLIT: AtomicU32 = AtomicU32::new(0);
/// Volume of the internal video player (f32 bits, 0 to 1).
static VIDEO_VOLUME: AtomicU32 = AtomicU32::new(1.0f32.to_bits());
/// The last volume that could be heard (f32 bits): what unmuting restores.
static VIDEO_LAST_NONZERO: AtomicU32 = AtomicU32::new(0.5f32.to_bits());
/// Whether the internal video player is muted.
static VIDEO_MUTED: AtomicBool = AtomicBool::new(false);
/// Playback speed of the internal video player (f64 bits).
static VIDEO_RATE: AtomicU64 = AtomicU64::new(1.0f64.to_bits());
/// Column view widths (px, 0 = default), in [`ViewColumn`] order.
static VIEW_COLUMN_W: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
/// The columns after Name, left to right (built-in and plugin columns).
static ORDER: RwLock<Option<Vec<ColKey>>> = RwLock::new(None);
/// User-resized widths of plugin columns (keyed by `plugin:<plugin-id>:<column-id>`).
static PLUGIN_WIDTHS: RwLock<BTreeMap<String, u16>> = RwLock::new(BTreeMap::new());
/// Plugin columns the user switched off in the header menu.
static PLUGIN_HIDDEN: RwLock<BTreeSet<String>> = RwLock::new(BTreeSet::new());

/// Column identity in the Details view: a built-in column or one contributed by a plugin.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ColKey {
    /// Built-in Details column.
    Builtin(Col),
    /// Plugin-contributed column, serialized as `plugin:<plugin-id>:<column-id>`.
    Plugin {
        /// Plugin manifest id.
        plugin_id: String,
        /// Column id declared in the plugin manifest.
        column_id: String,
    },
}

impl ColKey {
    /// Serialized key in `settings.json` (`column_order`, plugin width/hidden maps).
    pub(crate) fn key(&self) -> String {
        match self {
            Self::Builtin(col) => col.key().to_owned(),
            Self::Plugin {
                plugin_id,
                column_id,
            } => format!("plugin:{plugin_id}:{column_id}"),
        }
    }

    /// Parse a serialized key; unknown non-plugin keys return `None`.
    pub(crate) fn from_key(key: &str) -> Option<Self> {
        if let Some(col) = Col::from_key(key) {
            return Some(Self::Builtin(col));
        }
        let rest = key.strip_prefix("plugin:")?;
        let (plugin_id, column_id) = rest.split_once(':')?;
        if plugin_id.is_empty() || column_id.is_empty() {
            return None;
        }
        Some(Self::Plugin {
            plugin_id: plugin_id.to_owned(),
            column_id: column_id.to_owned(),
        })
    }

    /// Built-in column, if this key is one.
    pub(crate) const fn builtin(&self) -> Option<Col> {
        match self {
            Self::Builtin(col) => Some(*col),
            Self::Plugin { .. } => None,
        }
    }
}

/// Default ordering of built-in movable columns (Name is always first).
fn default_order() -> Vec<ColKey> {
    Col::MOVABLE.into_iter().map(ColKey::Builtin).collect()
}

/// Whether the column order is still the default (no plugin columns moved in either).
pub(crate) fn order_is_default() -> bool {
    order() == default_order()
}

/// Columns in Details view.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Col {
    /// The name column, always first. Its width covers the checkbox, the tree indent and the icon
    /// too; until the user sizes it, it follows the pane (see `explorer_layout::columns`).
    Name,
    Modified,
    Created,
    Type,
    Size,
    /// The extension alone ("jpg"), for when Type names it in words.
    Extension,
    /// R/H/S/A letters.
    Attributes,
    /// Where a symlink or junction points.
    LinkTarget,
}

impl Col {
    pub(crate) const ALL: [Self; 8] = [
        Self::Name,
        Self::Modified,
        Self::Created,
        Self::Type,
        Self::Size,
        Self::Extension,
        Self::Attributes,
        Self::LinkTarget,
    ];

    /// The columns after Name in their default order. Size comes last, where it has always been;
    /// the newer ones sit between Type and Size.
    pub(crate) const MOVABLE: [Self; 7] = [
        Self::Modified,
        Self::Created,
        Self::Type,
        Self::Extension,
        Self::Attributes,
        Self::LinkTarget,
        Self::Size,
    ];

    fn slot(self) -> &'static AtomicU32 {
        &WIDTHS[self as usize]
    }

    /// Key in `settings.json` (`column_order`).
    pub(crate) const fn key(self) -> &'static str {
        match self {
            Self::Name => "name",
            Self::Modified => "modified",
            Self::Created => "created",
            Self::Type => "type",
            Self::Size => "size",
            Self::Extension => "extension",
            Self::Attributes => "attributes",
            Self::LinkTarget => "link_target",
        }
    }

    pub(crate) fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.key() == key)
    }

    /// Header label.
    pub(crate) fn label(self) -> std::borrow::Cow<'static, str> {
        use rust_i18n::t;
        match self {
            Self::Name => t!("col.name"),
            Self::Modified => t!("col.modified"),
            Self::Created => t!("col.created"),
            Self::Type => t!("col.type"),
            Self::Size => t!("col.size"),
            Self::Extension => t!("col.extension"),
            Self::Attributes => t!("col.attributes"),
            Self::LinkTarget => t!("col.link_target"),
        }
    }

    /// The sort order this column's header picks; `None` for Link target (its values are read in
    /// the background, so there's nothing to sort the listing by yet).
    pub(crate) const fn sort_column(self) -> Option<arke_core::SortColumn> {
        use arke_core::SortColumn as S;
        Some(match self {
            Self::Name => S::Name,
            Self::Modified => S::Modified,
            Self::Created => S::Created,
            Self::Type => S::Type,
            Self::Size => S::Size,
            Self::Extension => S::Extension,
            Self::Attributes => S::Attributes,
            Self::LinkTarget => return None,
        })
    }

    /// Whether the column is switched on (Settings or the header menu). Name always is.
    pub(crate) fn shown(self) -> bool {
        match self {
            Self::Name => true,
            Self::Modified => show_modified(),
            Self::Created => show_created(),
            Self::Type => show_type(),
            Self::Size => show_size(),
            Self::Extension => SHOW_EXTENSION.load(Ordering::Relaxed),
            Self::Attributes => SHOW_ATTRIBUTES.load(Ordering::Relaxed),
            Self::LinkTarget => SHOW_LINK_TARGET.load(Ordering::Relaxed),
        }
    }

    /// Whether `settings` switch the column on (what [`Self::shown`] reads once applied).
    pub(crate) const fn enabled_in(self, settings: &Settings) -> bool {
        match self {
            Self::Name => true,
            Self::Modified => settings.show_modified,
            Self::Created => settings.show_created,
            Self::Type => settings.show_type,
            Self::Size => settings.show_size,
            Self::Extension => settings.show_extension,
            Self::Attributes => settings.show_attributes,
            Self::LinkTarget => settings.show_link_target,
        }
    }

    /// The setting behind [`Self::shown`]; `None` for Name, which can't be hidden.
    pub(crate) const fn setting(self, settings: &mut Settings) -> Option<&mut bool> {
        Some(match self {
            Self::Name => return None,
            Self::Modified => &mut settings.show_modified,
            Self::Created => &mut settings.show_created,
            Self::Type => &mut settings.show_type,
            Self::Size => &mut settings.show_size,
            Self::Extension => &mut settings.show_extension,
            Self::Attributes => &mut settings.show_attributes,
            Self::LinkTarget => &mut settings.show_link_target,
        })
    }

    fn default_width(self) -> Pixels {
        match self {
            Self::Name => theme::col_name_max(),
            // Full date-times are longer.
            Self::Modified | Self::Created if full_dates() => px(180.),
            Self::Modified | Self::Created => theme::col_modified(),
            Self::Type => theme::col_type(),
            Self::Size => theme::col_size(),
            Self::Extension => theme::col_extension(),
            Self::Attributes => theme::col_attributes(),
            Self::LinkTarget => theme::col_link_target(),
        }
    }

    /// Allowed width range
    pub(crate) fn clamp(self, width: Pixels) -> Pixels {
        let (min, max) = match self {
            Self::Name => (160., 1600.),
            _ => (56., 480.),
        };
        width.clamp(px(min), px(max))
    }
}

/// Column width (dragged value or default; Name's real default depends on the pane, see
/// [`user_width`]).
pub(crate) fn width(col: Col) -> Pixels {
    user_width(col).unwrap_or_else(|| col.default_width())
}

/// The width the user gave `col` (`None`: its default). Name has no fixed default, so layout
/// reads it from here.
pub(crate) fn user_width(col: Col) -> Option<Pixels> {
    match col.slot().load(Ordering::Relaxed) {
        0 => None,
        w => Some(px(w as f32)),
    }
}

/// Set a width while dragging (`None` resets); redraws all windows on change. Saving is up to the
/// caller (on release).
pub(crate) fn set_width(col: Col, width: Option<Pixels>) {
    let value = width.map_or(0, |w| f32::from(col.clamp(w)).round() as u32);
    if col.slot().swap(value, Ordering::Relaxed) != value {
        theme::touch();
    }
}

/// Current width for saving (`None` if never dragged).
pub(crate) fn stored_width(col: Col) -> Option<u16> {
    u16::try_from(col.slot().load(Ordering::Relaxed))
        .ok()
        .filter(|&w| w != 0)
}

/// Width of the search results' Location column: the dragged value, or its default.
pub(crate) fn location_width() -> Pixels {
    match SEARCH_LOCATION_W.load(Ordering::Relaxed) {
        0 => theme::col_location(),
        w => px(w as f32),
    }
}

/// Set the Location column's width while dragging (`None` resets); redraws all windows on
/// change. Saving is up to the caller (on release).
pub(crate) fn set_location_width(width: Option<Pixels>) {
    let value = width.map_or(0, |w| f32::from(w.clamp(px(56.), px(480.))).round() as u32);
    if SEARCH_LOCATION_W.swap(value, Ordering::Relaxed) != value {
        theme::touch();
    }
}

/// Current Location column width for saving (`None` if never dragged).
pub(crate) fn stored_location_width() -> Option<u16> {
    u16::try_from(SEARCH_LOCATION_W.load(Ordering::Relaxed))
        .ok()
        .filter(|&w| w != 0)
}

/// Width the preview pane was dragged to (`None`: automatic, follows the window).
pub(crate) fn preview_width() -> Option<Pixels> {
    match PREVIEW_W.load(Ordering::Relaxed) {
        0 => None,
        w => Some(px(w as f32)),
    }
}

/// Set the preview pane width while dragging (`None` goes back to automatic); redraws all windows
/// on change. The caller clamps it and saves it on release.
pub(crate) fn set_preview_width(width: Option<Pixels>) {
    let value = width.map_or(0, |w| f32::from(w).round().max(1.) as u32);
    if PREVIEW_W.swap(value, Ordering::Relaxed) != value {
        theme::touch();
    }
}

/// Smallest and largest share (thousandths) of the preview pane's height the content may take
/// when dragged: the name and details below keep room, and the content stays big enough to drag
/// back.
pub(crate) const PREVIEW_SPLIT_RANGE: (u32, u32) = (150, 800);

/// Share of the preview pane's height the preview content takes (`None`: automatic).
pub(crate) fn preview_split() -> Option<f32> {
    match PREVIEW_SPLIT.load(Ordering::Relaxed) {
        0 => None,
        v => Some(v as f32 / 1000.),
    }
}

/// Sets the share (0 to 1) while dragging, kept within [`PREVIEW_SPLIT_RANGE`] (`None` goes back
/// to automatic); redraws all windows on change. Saved on release by the caller.
pub(crate) fn set_preview_split(share: Option<f32>) {
    let value = share.map_or(0, |s| {
        ((s * 1000.).round().max(0.) as u32).clamp(PREVIEW_SPLIT_RANGE.0, PREVIEW_SPLIT_RANGE.1)
    });
    if PREVIEW_SPLIT.swap(value, Ordering::Relaxed) != value {
        theme::touch();
    }
}

/// Current share for saving (`None` if automatic).
pub(crate) fn stored_preview_split() -> Option<u16> {
    u16::try_from(PREVIEW_SPLIT.load(Ordering::Relaxed))
        .ok()
        .filter(|&v| v != 0)
}

/// Current preview pane width for saving (`None` if automatic).
pub(crate) fn stored_preview_width() -> Option<u16> {
    u16::try_from(PREVIEW_W.load(Ordering::Relaxed))
        .ok()
        .filter(|&w| w != 0)
}

/// One wheel notch on the volume control, and the quietest volume unmuting restores.
pub(crate) const VOLUME_STEP: f32 = 0.05;

/// Volume the internal video player plays at (0 to 1).
pub(crate) fn video_volume() -> f32 {
    f32::from_bits(VIDEO_VOLUME.load(Ordering::Relaxed)).clamp(0., 1.)
}

/// Sets the player's volume (0 to 1), kept for the next video too. Callers redraw. Rounding
/// noise at either end snaps to 0 or 1, and a volume that can be heard is remembered for
/// unmuting.
pub(crate) fn set_video_volume(volume: f32) {
    if volume.is_finite() {
        let volume = if volume < 0.001 {
            0.
        } else if volume > 0.999 {
            1.
        } else {
            volume
        };
        VIDEO_VOLUME.store(volume.to_bits(), Ordering::Relaxed);
        if volume >= VOLUME_STEP {
            set_video_last_nonzero(volume);
        }
    }
}

/// What unmuting restores: the last volume that could be heard, or 50% when none was set.
pub(crate) fn video_last_nonzero() -> f32 {
    f32::from_bits(VIDEO_LAST_NONZERO.load(Ordering::Relaxed)).clamp(VOLUME_STEP, 1.)
}

/// Remembers `volume` as the last one that could be heard.
pub(crate) fn set_video_last_nonzero(volume: f32) {
    if volume.is_finite() && volume > 0. {
        VIDEO_LAST_NONZERO.store(volume.clamp(0., 1.).to_bits(), Ordering::Relaxed);
    }
}

/// Whether the internal video player is muted.
pub(crate) fn video_muted() -> bool {
    VIDEO_MUTED.load(Ordering::Relaxed)
}

/// Sets whether the player is muted, kept for the next video too. Callers redraw.
pub(crate) fn set_video_muted(muted: bool) {
    VIDEO_MUTED.store(muted, Ordering::Relaxed);
}

/// The speeds the player may run at.
pub(crate) const VIDEO_RATE_RANGE: (f64, f64) = (0.25, 4.0);

/// Speed the internal video player runs at, as a multiple of normal (1 is normal).
pub(crate) fn video_rate() -> f64 {
    let rate = f64::from_bits(VIDEO_RATE.load(Ordering::Relaxed));
    if rate.is_finite() {
        rate.clamp(VIDEO_RATE_RANGE.0, VIDEO_RATE_RANGE.1)
    } else {
        1.
    }
}

/// Sets the player's speed, kept for the next video too (this session only, like the volume: it
/// has no place in the settings file). Callers redraw.
pub(crate) fn set_video_rate(rate: f64) {
    if rate.is_finite() {
        VIDEO_RATE.store(
            rate.clamp(VIDEO_RATE_RANGE.0, VIDEO_RATE_RANGE.1).to_bits(),
            Ordering::Relaxed,
        );
    }
}

/// The column view's resizable columns (the third one, the preview, takes what they leave).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ViewColumn {
    Parent,
    Current,
}

/// Width the user gave a column view column (`None`: its default).
pub(crate) fn view_column_width(col: ViewColumn) -> Option<Pixels> {
    match VIEW_COLUMN_W[col as usize].load(Ordering::Relaxed) {
        0 => None,
        w => Some(px(w as f32)),
    }
}

/// Set a column view width while dragging or fitting (the caller clamps it); redraws all windows
/// on change. Saving is up to the caller.
pub(crate) fn set_view_column_width(col: ViewColumn, width: Option<Pixels>) {
    let value = width.map_or(0, |w| f32::from(w).round().max(1.) as u32);
    if VIEW_COLUMN_W[col as usize].swap(value, Ordering::Relaxed) != value {
        theme::touch();
    }
}

/// Current column view widths for saving.
pub(crate) fn stored_view_column_widths() -> crate::settings::ColumnViewWidths {
    let get = |col: ViewColumn| {
        u16::try_from(VIEW_COLUMN_W[col as usize].load(Ordering::Relaxed))
            .ok()
            .filter(|&w| w != 0)
    };
    crate::settings::ColumnViewWidths {
        parent: get(ViewColumn::Parent),
        current: get(ViewColumn::Current),
    }
}

/// The columns after Name, left to right (shown or not), built-in and plugin columns included.
pub(crate) fn order() -> Vec<ColKey> {
    ORDER
        .read()
        .clone()
        .unwrap_or_else(default_order)
}

/// Reads `column_order` from settings: known keys in their saved order, then any built-in column
/// the list doesn't mention at its default place (right after the default neighbor that precedes
/// it). Plugin keys are kept as-is (even if the plugin is currently gone), so their place survives
/// plugins being disabled or uninstalled.
pub(crate) fn parse_order(keys: &[String]) -> Vec<ColKey> {
    let mut order: Vec<ColKey> = Vec::with_capacity(Col::MOVABLE.len());
    for key in keys {
        let Some(key) = ColKey::from_key(key) else {
            continue;
        };
        if key.builtin() == Some(Col::Name) || order.contains(&key) {
            continue;
        }
        order.push(key);
    }
    for (ix, col) in Col::MOVABLE.into_iter().enumerate() {
        let key = ColKey::Builtin(col);
        if order.contains(&key) {
            continue;
        }
        let after = Col::MOVABLE[..ix].iter().rev().find_map(|prev| {
            let prev = ColKey::Builtin(*prev);
            order.iter().position(|c| *c == prev)
        });
        order.insert(after.map_or(0, |at| at + 1), key);
    }
    order
}

/// `order` with `moved` placed where `target` is: before it when moving left, after it when moving
/// right (what dragging a header onto another does). `target` Name means the first place.
pub(crate) fn reordered(order: Vec<ColKey>, moved: &ColKey, target: &ColKey) -> Vec<ColKey> {
    let Some(from) = order.iter().position(|c| c == moved) else {
        return order;
    };
    let to = if target.builtin() == Some(Col::Name) {
        0
    } else {
        match order.iter().position(|c| c == target) {
            Some(to) => to,
            None => return order,
        }
    };
    let mut list = order;
    let col = list.remove(from);
    list.insert(to, col);
    list
}

/// Settings value for `order`.
pub(crate) fn order_keys(order: &[ColKey]) -> Vec<String> {
    order.iter().map(ColKey::key).collect()
}

/// Width of a plugin column: user-dragged value, else the manifest's `default_width`, else 120 px.
pub(crate) fn plugin_width(key: &str, default_width: Option<u16>) -> Pixels {
    let stored = PLUGIN_WIDTHS.read().get(key).copied();
    px(f32::from(
        stored.or(default_width).unwrap_or(120).clamp(48, 1200),
    ))
}


/// All stored plugin column widths.
pub(crate) fn stored_plugin_widths() -> BTreeMap<String, u16> {
    PLUGIN_WIDTHS.read().clone()
}

/// Set a plugin column's width; `None` resets it to the manifest default.
pub(crate) fn set_plugin_width(key: &str, width: Option<Pixels>) {
    let value = width.map(|w| {
        u16::try_from(f32::from(w).round().max(0.) as i32)
            .unwrap_or(1200)
            .clamp(48, 1200)
    });
    let mut widths = PLUGIN_WIDTHS.write();
    let old = match value {
        Some(w) => widths.insert(key.to_owned(), w),
        None => widths.remove(key),
    };
    if old != value {
        drop(widths);
        theme::touch();
    }
}

/// Whether a plugin column is shown (shown by default until switched off).
pub(crate) fn plugin_column_shown(key: &str) -> bool {
    !PLUGIN_HIDDEN.read().contains(key)
}

/// Apply settings; redraws all windows on change.
pub(crate) fn apply(settings: &Settings) {
    let mut changed = false;
    for (slot, value) in [
        (&FULL_DATES, settings.full_dates),
        (&SHOW_MODIFIED, settings.show_modified),
        (&SHOW_CREATED, settings.show_created),
        (&SHOW_TYPE, settings.show_type),
        (&SHOW_SIZE, settings.show_size),
        (&SHOW_EXTENSION, settings.show_extension),
        (&SHOW_ATTRIBUTES, settings.show_attributes),
        (&SHOW_LINK_TARGET, settings.show_link_target),
    ] {
        changed |= slot.swap(value, Ordering::Relaxed) != value;
    }
    SINGLE_CLICK.store(settings.single_click, Ordering::Relaxed);
    POINT_TO_SELECT.store(settings.point_to_select, Ordering::Relaxed);
    crate::win_fast_recycle::set_enabled(settings.fast_recycle);
    crate::win_fast_copy::set_enabled(settings.fast_copy);
    for col in Col::ALL {
        let value = settings.column_widths.get(col).map_or(0, u32::from);
        changed |= col.slot().swap(value, Ordering::Relaxed) != value;
    }
    let location = settings.column_widths.location.map_or(0, u32::from);
    changed |= SEARCH_LOCATION_W.swap(location, Ordering::Relaxed) != location;
    let preview = settings.preview_width.map_or(0, u32::from);
    changed |= PREVIEW_W.swap(preview, Ordering::Relaxed) != preview;
    // Clamped like a drag: a hand-edited value can't hide the name and details or the content.
    let split = settings.preview_split.map_or(0, |v| {
        u32::from(v).clamp(PREVIEW_SPLIT_RANGE.0, PREVIEW_SPLIT_RANGE.1)
    });
    changed |= PREVIEW_SPLIT.swap(split, Ordering::Relaxed) != split;
    let view_columns = settings.column_view_widths;
    for (col, width) in [
        (ViewColumn::Parent, view_columns.parent),
        (ViewColumn::Current, view_columns.current),
    ] {
        let value = width.map_or(0, u32::from);
        changed |= VIEW_COLUMN_W[col as usize].swap(value, Ordering::Relaxed) != value;
    }
    let order = parse_order(&settings.column_order);
    {
        let mut current = ORDER.write();
        if current.as_ref() != Some(&order) {
            *current = Some(order);
            changed = true;
        }
        drop(current);
    }
    {
        let mut widths = PLUGIN_WIDTHS.write();
        if *widths != settings.plugin_column_widths {
            *widths = settings.plugin_column_widths.clone();
            changed = true;
        }
        drop(widths);
    }
    {
        let mut hidden = PLUGIN_HIDDEN.write();
        let next: BTreeSet<String> = settings.plugin_columns_hidden.iter().cloned().collect();
        if *hidden != next {
            *hidden = next;
            changed = true;
        }
        drop(hidden);
    }
    // Size units are set in core, where the formatting lives.
    changed |= arke_core::format::set_decimal_sizes(settings.decimal_sizes);
    if changed {
        theme::touch();
    }
}

/// Show full date-times for Modified (instead of short forms like "Today 07:49").
pub(crate) fn full_dates() -> bool {
    FULL_DATES.load(Ordering::Relaxed)
}

pub(crate) fn show_modified() -> bool {
    SHOW_MODIFIED.load(Ordering::Relaxed)
}

pub(crate) fn show_created() -> bool {
    SHOW_CREATED.load(Ordering::Relaxed)
}

pub(crate) fn show_type() -> bool {
    SHOW_TYPE.load(Ordering::Relaxed)
}

pub(crate) fn show_size() -> bool {
    SHOW_SIZE.load(Ordering::Relaxed)
}

/// Open on single click (on release; select with Ctrl/Shift click, marquee or keyboard).
pub(crate) fn single_click() -> bool {
    SINGLE_CLICK.load(Ordering::Relaxed)
}

/// Single-click mode selects the item the pointer rests on (#46).
pub(crate) fn point_to_select() -> bool {
    single_click() && POINT_TO_SELECT.load(Ordering::Relaxed)
}

/// Modified column width: dragged value or default (full date-times are longer).
pub(crate) fn modified_width() -> Pixels {
    width(Col::Modified)
}

pub(crate) fn size_width() -> Pixels {
    width(Col::Size)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(cols: &[&str]) -> Vec<String> {
        cols.iter().map(|&k| k.to_owned()).collect()
    }

    /// Saved orders load as saved; unknown keys, Name and repeats are dropped, and columns the file
    /// doesn't know yet appear at their default place. Plugin keys survive uninstalled plugins.
    #[test]
    fn column_order_loads_leniently() {
        let mut expected: Vec<ColKey> =
            Col::MOVABLE.into_iter().map(ColKey::Builtin).collect();
        assert_eq!(parse_order(&[]), expected);
        let order = parse_order(&keys(&[
            "size",
            "type",
            "name",
            "hologram",
            "type",
            "modified",
            "plugin:com.arke.cad:layer",
        ]));
        expected = vec![
            ColKey::Builtin(Col::Size),
            ColKey::Builtin(Col::Type),
            ColKey::Builtin(Col::Extension),
            ColKey::Builtin(Col::Attributes),
            ColKey::Builtin(Col::LinkTarget),
            ColKey::Builtin(Col::Modified),
            ColKey::Builtin(Col::Created),
            ColKey::Plugin {
                plugin_id: "com.arke.cad".to_owned(),
                column_id: "layer".to_owned(),
            },
        ];
        assert_eq!(order, expected);
        let all = order_keys(&order);
        assert!(all.contains(&"plugin:com.arke.cad:layer".to_owned()));
        assert_eq!(parse_order(&all), order, "round trip");
        // Malformed plugin keys are ignored, not mistaken for built-ins.
        assert!(ColKey::from_key("plugin:").is_none());
        assert!(ColKey::from_key("plugin:id:").is_none());
        assert!(ColKey::from_key("plugin::col").is_none());
        assert!(ColKey::from_key("hologram").is_none());
    }

    /// Dragging right lands after the target, dragging left before it, onto Name goes first.
    #[test]
    fn reordering_moves_one_column() {
        let start: Vec<ColKey> = Col::MOVABLE.into_iter().map(ColKey::Builtin).collect();
        let builtin = |c| ColKey::Builtin(c);
        let right = reordered(start.clone(), &builtin(Col::Modified), &builtin(Col::Type));
        assert_eq!(
            &right[..3],
            &[
                builtin(Col::Created),
                builtin(Col::Type),
                builtin(Col::Modified)
            ]
        );
        let left = reordered(start.clone(), &builtin(Col::Size), &builtin(Col::Created));
        assert_eq!(
            &left[..3],
            &[
                builtin(Col::Modified),
                builtin(Col::Size),
                builtin(Col::Created)
            ]
        );
        let first = reordered(start.clone(), &builtin(Col::LinkTarget), &builtin(Col::Name));
        assert_eq!(first[0], builtin(Col::LinkTarget));
        assert_eq!(reordered(start, &builtin(Col::Type), &builtin(Col::Type)), {
            Col::MOVABLE.into_iter().map(ColKey::Builtin).collect::<Vec<_>>()
        });
    }

    /// Plugin column widths and visibility live in the same preference store as built-ins.
    #[test]
    fn plugin_column_width_and_visibility_round_trip() {
        let key = "plugin:com.arke.cad:layer";
        assert_eq!(plugin_width(key, Some(140)), px(140.));
        assert_eq!(plugin_width("plugin:com.arke.cad:other", None), px(120.));
        set_plugin_width(key, Some(px(220.5)));
        assert_eq!(stored_plugin_widths().get(key).copied(), Some(221));
        assert_eq!(plugin_width(key, Some(140)), px(221.));
        set_plugin_width(key, None);
        assert_eq!(stored_plugin_widths().get(key).copied(), None);
        assert!(plugin_column_shown(key));
    }
}
