//! 插件扩展列：单元格 / 徽章的异步批量求值、缓存、排序与徽章渲染。
//!
//! 只对当前可见窗口及其两侧少量预取条目发起 `evaluate-cells`，所有 WASM 调用都在后台线程，
//! UI 线程只读写内存缓存。切换目录、刷新或插件变更时通过 [`BatchGeneration`] 取消旧批次，
//! 过期结果按令牌直接丢弃；失败或超时的单元格在界面上显示为 `—`。

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering as AtomicOrdering;
use std::time::{Duration, UNIX_EPOCH};

use arke_core::{Entry, Gen};
use arke_plugins::manifest::ColumnSort;
use arke_plugins::{
    BatchGeneration, BatchToken, CellBadge, CellCache, CellKey, CellValue, FileRef,
};
use gpui::{AnyElement, Context, IntoElement, SharedString, div, prelude::*, px};

use super::{AppEvent, Explorer, ViewMode, spawn_thread};
use crate::plugins::{
    PluginBadgeContribution, PluginColumnContribution, PluginContributions, PluginService,
};
use crate::prefs::ColKey;
use crate::theme;
use crate::workspace::TooltipBelowExt as _;

/// 单元格缓存容量上限（约 8192 项，超出后淘汰最久未使用项）。
const CELL_CACHE_CAPACITY: usize = 8192;
/// 单批插件求值超时：2 秒后放弃，界面显示 `—`，不阻塞滚动。
pub(crate) const CELL_TIMEOUT: Duration = Duration::from_secs(2);
/// 可见窗口两侧的预取条目数（合计约 64 条）。
const PREFETCH_ITEMS: usize = 32;
/// 单批最多收集的单元格请求数，避免一次渲染堆积过多任务。
const MAX_BATCH_REQUESTS: usize = 512;
/// 插件列多键排序最多保留的键数。
const MAX_PLUGIN_SORT_KEYS: usize = 3;

/// 一次后台批量求值的结果。
pub(crate) struct PluginCellsOutcome {
    /// 成功求得的单元格（按缓存键）。
    pub(crate) ready: Vec<(CellKey, CellValue)>,
    /// 超时或报错的缓存键（界面显示 `—`）。
    pub(crate) failed: Vec<CellKey>,
}

/// 插件列 / 徽章的运行状态（列定义、缓存、取消器与排序键）。
pub(crate) struct PluginColumns {
    /// 最近一次同步的 [`PluginService::revision`]。
    pub(super) revision: Option<u64>,
    /// 当前启用插件声明的列定义。
    pub(super) columns: Vec<PluginColumnContribution>,
    /// 当前启用插件声明的徽章定义。
    pub(super) badges: Vec<PluginBadgeContribution>,
    /// 单元格结果缓存。
    cache: CellCache<CellValue>,
    /// 已失败（超时 / 报错）的缓存键，避免每帧重试。
    failed: HashSet<CellKey>,
    /// 正在后台求值的缓存键。
    pending: HashSet<CellKey>,
    /// 批次代际取消器。
    generation: BatchGeneration,
    /// 最近一次调度对应的列表标识 `(generation, version, tree revision)`。
    seen: Option<(Gen, u64, u64)>,
    /// 插件列排序键与方向（按优先级），支持 Shift+点击多键排序。
    pub(super) sort_keys: Vec<(ColKey, bool)>,
}

impl Default for PluginColumns {
    fn default() -> Self {
        Self {
            revision: None,
            columns: Vec::new(),
            badges: Vec::new(),
            cache: CellCache::new(CELL_CACHE_CAPACITY),
            failed: HashSet::new(),
            pending: HashSet::new(),
            generation: BatchGeneration::new(),
            seen: None,
            sort_keys: Vec::new(),
        }
    }
}

impl PluginColumns {
    /// 按 `key` 查找插件列定义。
    pub(super) fn column(&self, key: &ColKey) -> Option<&PluginColumnContribution> {
        self.columns.iter().find(|col| col.key() == *key)
    }

    /// 插件列排序键中的位置与方向。
    pub(super) fn sort_key_of(&self, key: &ColKey) -> Option<(usize, bool)> {
        self.sort_keys
            .iter()
            .position(|(k, _)| k == key)
            .map(|ix| (ix, self.sort_keys[ix].1))
    }

    /// 点击插件列头：无 Shift 时独占该列（再次点击翻转），Shift 时追加为多键排序。
    pub(super) fn toggle_sort(&mut self, key: ColKey, shift: bool, sort: ColumnSort) {
        let starts_ascending = matches!(sort, ColumnSort::Text);
        if !shift {
            let next = match self.sort_keys.as_slice() {
                [(only, ascending)] if *only == key => !*ascending,
                _ => starts_ascending,
            };
            self.sort_keys = vec![(key, next)];
            return;
        }
        if let Some((_, ascending)) = self.sort_keys.iter_mut().find(|(k, _)| *k == key) {
            *ascending = !*ascending;
        } else if self.sort_keys.len() < MAX_PLUGIN_SORT_KEYS {
            self.sort_keys.push((key, starts_ascending));
        }
    }

    /// 对基线顺序按插件列排序：已求值项在前、未求值项保持原相对顺序排在后面。
    pub(super) fn sorted(&self, entries: &[Entry], dir: &Path) -> Vec<Entry> {
        let mut out = entries.to_vec();
        if self.sort_keys.is_empty() {
            return out;
        }
        out.sort_by(|a, b| self.compare_entries(dir, a, b));
        out
    }

    fn compare_entries(&self, dir: &Path, a: &Entry, b: &Entry) -> Ordering {
        for (key, ascending) in &self.sort_keys {
            let Some(def) = self.column(key) else {
                continue;
            };
            let ca = self.cell_value(dir, a, &def.plugin_id, &def.plugin_version, &def.column.id);
            let cb = self.cell_value(dir, b, &def.plugin_id, &def.plugin_version, &def.column.id);
            let ord = match (ca, cb) {
                (Some(a), Some(b)) => {
                    let ord = compare_cells(&a, &b, def.column.sort);
                    if *ascending { ord } else { ord.reverse() }
                }
                // 未求值行稳定排后，不随方向翻转。
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => Ordering::Equal,
            };
            if ord != Ordering::Equal {
                return ord;
            }
        }
        Ordering::Equal
    }

    fn cell_value(
        &self,
        dir: &Path,
        entry: &Entry,
        plugin_id: &str,
        plugin_version: &str,
        col_id: &str,
    ) -> Option<CellValue> {
        self.cache
            .get(&cell_key(dir, entry, plugin_id, plugin_version, col_id))
    }

    /// 取消当前批次并清空在途记录。
    pub(super) fn cancel(&mut self) {
        self.generation.cancel();
        self.pending.clear();
    }

    /// 读取某缓存键的状态：缓存值 / 失败 / 在途 / 缺失。
    fn lookup(&self, key: &CellKey) -> CellLookup {
        if let Some(value) = self.cache.get(key) {
            return CellLookup::Value(value);
        }
        if self.failed.contains(key) {
            return CellLookup::Failed;
        }
        if self.pending.contains(key) {
            return CellLookup::Loading;
        }
        CellLookup::Missing
    }
}

/// 单元格界面状态。
#[derive(Clone, Debug)]
pub(super) enum CellLookup {
    /// 已求得的值。
    Value(CellValue),
    /// 已失败（超时 / 报错），显示 `—`。
    Failed,
    /// 正在后台求值。
    Loading,
    /// 尚未请求。
    Missing,
}

/// 比较两个已求值的单元格。
fn compare_cells(a: &CellValue, b: &CellValue, sort: ColumnSort) -> Ordering {
    let sa = if a.sort.is_empty() { &a.display } else { &a.sort };
    let sb = if b.sort.is_empty() { &b.display } else { &b.sort };
    match sort {
        ColumnSort::Text => sa.to_lowercase().cmp(&sb.to_lowercase()),
        ColumnSort::Number => match (sa.trim().parse::<f64>(), sb.trim().parse::<f64>()) {
            (Ok(x), Ok(y)) => x.partial_cmp(&y).unwrap_or(Ordering::Equal),
            (Ok(_), Err(_)) => Ordering::Less,
            (Err(_), Ok(_)) => Ordering::Greater,
            (Err(_), Err(_)) => sa.cmp(sb),
        },
        ColumnSort::Timestamp => match (sa.trim().parse::<i64>(), sb.trim().parse::<i64>()) {
            (Ok(x), Ok(y)) => x.cmp(&y),
            (Ok(_), Err(_)) => Ordering::Less,
            (Err(_), Ok(_)) => Ordering::Greater,
            (Err(_), Err(_)) => sa.cmp(sb),
        },
    }
}

/// 条目扩展名；目录或无扩展名返回 `None`。
pub(super) fn entry_extension(entry: &Entry) -> Option<&str> {
    let ext = entry.extension();
    (!ext.is_empty()).then_some(ext)
}

/// 条目在磁盘上的绝对路径字符串。
fn entry_path(dir: &Path, entry: &Entry) -> String {
    dir.join(&*entry.name).to_string_lossy().into_owned()
}

/// 条目修改时间（Unix 秒）。
fn entry_mtime(entry: &Entry) -> u64 {
    entry
        .modified
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs())
}

/// 构造插件单元格缓存键。
fn cell_key(
    dir: &Path,
    entry: &Entry,
    plugin_id: &str,
    plugin_version: &str,
    col_id: &str,
) -> CellKey {
    CellKey::new(
        entry_path(dir, entry),
        entry_mtime(entry),
        entry.size,
        plugin_id,
        plugin_version,
        col_id,
    )
}

/// 构造传给插件的文件引用。
pub(super) fn file_ref(dir: &Path, entry: &Entry) -> FileRef {
    let path = dir.join(&*entry.name);
    let name = path
        .file_name()
        .map_or_else(|| entry.name.to_string(), |n| n.to_string_lossy().into_owned());
    FileRef {
        path: path.to_string_lossy().into_owned(),
        name,
        size: entry.size,
        mtime: entry_mtime(entry),
        is_dir: entry.is_dir_like(),
    }
}

/// 一个待求值的单元格请求。
struct CellRequest {
    plugin_id: String,
    file: FileRef,
    col_id: String,
    key: CellKey,
}

impl Explorer {
    /// 每帧渲染前同步插件列定义与可见窗口求值批次（不阻塞 UI 线程）。
    #[allow(
        clippy::too_many_lines,
        reason = "column sync, visible-range collection, per-plugin grouping and dispatch form one flow"
    )]
    pub(super) fn sync_plugin_columns(&mut self, cx: &mut Context<Self>) {
        let service = PluginService::global(cx);
        let revision = service.as_ref().map_or(0, PluginService::revision);
        if self.plugin_columns.revision != Some(revision) {
            self.plugin_columns.revision = Some(revision);
            self.plugin_columns.cancel();
            self.plugin_columns.failed.clear();
            let contributions = service
                .as_ref()
                .map_or_else(PluginContributions::default, PluginService::contributions);
            let PluginContributions {
                columns, badges, ..
            } = contributions;
            self.plugin_columns.columns = columns;
            self.plugin_columns.badges = badges;
            // 插件列被卸载/禁用后，清掉指向已消失列的排序键。
            let keys: HashSet<ColKey> = self
                .plugin_columns
                .columns
                .iter()
                .map(PluginColumnContribution::key)
                .collect();
            self.plugin_columns.sort_keys.retain(|(k, _)| keys.contains(k));
        }
        let Some(service) = service else {
            self.plugin_columns.cancel();
            return;
        };
        if self.plugin_columns.columns.is_empty() && self.plugin_columns.badges.is_empty() {
            self.plugin_columns.cancel();
            return;
        }
        if self.search_mode || self.view_mode == ViewMode::Columns {
            self.plugin_columns.cancel();
            return;
        }
        let Some(model) = self.model.as_ref() else {
            self.plugin_columns.cancel();
            return;
        };
        let listing = (model.generation, model.version, self.tree_revision());
        if self.plugin_columns.seen != Some(listing) {
            self.plugin_columns.seen = Some(listing);
            self.plugin_columns.cancel();
            self.plugin_columns.failed.clear();
        }
        let dir = model.path.clone();
        let Some(entries) = self.view() else {
            return;
        };
        if entries.is_empty() {
            return;
        }
        let details = self.view_mode == ViewMode::Details;
        let columns: Vec<PluginColumnContribution> = if details {
            self.detail_columns()
                .into_iter()
                .filter_map(|col| match col {
                    super::details::DetailColumn::Plugin(key) => {
                        self.plugin_columns.column(&key).cloned()
                    }
                    super::details::DetailColumn::Builtin(_) => None,
                })
                .collect()
        } else {
            Vec::new()
        };
        let badges = &self.plugin_columns.badges;
        // 可见条目索引：Details 按显示行换算（含分组标题），网格按行列换算，再向两侧预取。
        let visible_items: Vec<usize> = if details {
            let rows = self.rows_on_screen(&self.scroll);
            let start = rows.start.saturating_sub(PREFETCH_ITEMS);
            let end = (rows.end + PREFETCH_ITEMS).min(self.display_len(entries.len()));
            (start..end).filter_map(|row| self.item_at_row(row)).collect()
        } else {
            let grid_cols = self.grid_cols.max(1);
            let rows = self.rows_on_screen(&self.scroll);
            let first = rows.start.saturating_mul(grid_cols);
            let last = rows.end.saturating_mul(grid_cols).min(entries.len());
            let start = first.saturating_sub(PREFETCH_ITEMS);
            let end = (last + PREFETCH_ITEMS).min(entries.len());
            (start..end).collect()
        };
        let mut requests: Vec<CellRequest> = Vec::new();
        let mut seen_keys: HashSet<CellKey> = HashSet::new();
        for ix in visible_items {
            let Some(entry) = entries.get(ix) else {
                continue;
            };
            let ext = entry_extension(entry);
            let is_dir = entry.is_dir_like();
            // Details：对每个匹配的自定义列求值。
            for def in &columns {
                if !arke_plugins::column_matches(&def.column, is_dir, ext) {
                    continue;
                }
                let key = cell_key(
                    &dir,
                    entry,
                    &def.plugin_id,
                    &def.plugin_version,
                    &def.column.id,
                );
                if self.plugin_columns.cache.get(&key).is_some()
                    || self.plugin_columns.failed.contains(&key)
                    || self.plugin_columns.pending.contains(&key)
                    || !seen_keys.insert(key.clone())
                {
                    continue;
                }
                if requests.len() >= MAX_BATCH_REQUESTS {
                    break;
                }
                requests.push(CellRequest {
                    plugin_id: def.plugin_id.clone(),
                    file: file_ref(&dir, entry),
                    col_id: def.column.id.clone(),
                    key,
                });
            }
            // 列表行与图标网格都要渲染状态徽章，徽章 id 走同一 `evaluate-cells` 批次。
            for badge in badges {
                if !arke_plugins::badge_matches(&badge.badge, is_dir, ext) {
                    continue;
                }
                let key = cell_key(
                    &dir,
                    entry,
                    &badge.plugin_id,
                    &badge.plugin_version,
                    &badge.badge.id,
                );
                if self.plugin_columns.cache.get(&key).is_some()
                    || self.plugin_columns.failed.contains(&key)
                    || self.plugin_columns.pending.contains(&key)
                    || !seen_keys.insert(key.clone())
                {
                    continue;
                }
                if requests.len() >= MAX_BATCH_REQUESTS {
                    break;
                }
                requests.push(CellRequest {
                    plugin_id: badge.plugin_id.clone(),
                    file: file_ref(&dir, entry),
                    col_id: badge.badge.id.clone(),
                    key,
                });
            }
            if requests.len() >= MAX_BATCH_REQUESTS {
                break;
            }
        }
        if requests.is_empty() {
            return;
        }
        // 每次新批次都会取消上一批仍在执行的调用。
        let token = self
            .plugin_columns
            .generation
            .begin(model.generation, model.version);
        for req in &requests {
            self.plugin_columns.pending.insert(req.key.clone());
        }
        let mut groups: BTreeMap<String, Vec<CellRequest>> = BTreeMap::new();
        for req in requests {
            groups.entry(req.plugin_id.clone()).or_default().push(req);
        }
        let tx = self.events_tx.clone();
        spawn_thread("plugin-cells", move || {
            let cancel = token.cancel_flag();
            let mut ready: Vec<(CellKey, CellValue)> = Vec::new();
            let mut failed: Vec<CellKey> = Vec::new();
            for (plugin_id, reqs) in groups {
                if cancel.load(AtomicOrdering::Relaxed) {
                    break;
                }
                let mut files: Vec<FileRef> = Vec::new();
                let mut file_ix: HashMap<(String, u64, u64), usize> = HashMap::new();
                let mut col_ids: Vec<String> = Vec::new();
                let mut col_ix: HashMap<String, usize> = HashMap::new();
                let mut positions: Vec<(usize, usize, CellKey)> = Vec::new();
                for req in reqs {
                    let file_key = (req.file.path.clone(), req.file.mtime, req.file.size);
                    let fi = *file_ix.entry(file_key).or_insert_with(|| {
                        files.push(req.file.clone());
                        files.len() - 1
                    });
                    let ci = *col_ix.entry(req.col_id.clone()).or_insert_with(|| {
                        col_ids.push(req.col_id.clone());
                        col_ids.len() - 1
                    });
                    positions.push((fi, ci, req.key));
                }
                match service.evaluate_cells_blocking(
                    &plugin_id,
                    &files,
                    &col_ids,
                    CELL_TIMEOUT,
                    Arc::clone(&cancel),
                ) {
                    Ok(rows) => {
                        for (fi, ci, key) in positions {
                            if let Some(value) = rows.get(fi).and_then(|row| row.get(ci)) {
                                ready.push((key, value.clone()));
                            } else {
                                log::warn!(
                                    "plugin {plugin_id} evaluate-cells returned too few rows"
                                );
                                failed.push(key);
                            }
                        }
                    }
                    Err(err) => {
                        if !cancel.load(AtomicOrdering::Relaxed) {
                            log::warn!("plugin {plugin_id} evaluate-cells failed: {err}");
                        }
                        for (_, _, key) in positions {
                            failed.push(key);
                        }
                    }
                }
            }
            if cancel.load(AtomicOrdering::Relaxed) {
                return;
            }
            if ready.is_empty() && failed.is_empty() {
                return;
            }
            let _ = tx.send(AppEvent::PluginCells {
                token: token.clone(),
                outcome: PluginCellsOutcome { ready, failed },
            });
        });
    }

    /// 处理后台批量求值结果；过期令牌（切目录 / 刷新 / 插件变更）直接丢弃。
    pub(super) fn handle_plugin_cells(
        &mut self,
        token: &BatchToken,
        outcome: PluginCellsOutcome,
        cx: &mut Context<Self>,
    ) {
        if !self.plugin_columns.generation.is_current(token) {
            return;
        }
        let mut changed = false;
        for (key, value) in outcome.ready {
            self.plugin_columns.pending.remove(&key);
            self.plugin_columns.cache.insert(key, value);
            changed = true;
        }
        for key in outcome.failed {
            self.plugin_columns.pending.remove(&key);
            self.plugin_columns.failed.insert(key);
            changed = true;
        }
        if changed {
            cx.notify();
        }
    }

    /// 插件列在给定条目上的单元格状态（不匹配该列适用范围时返回 `None`）。
    pub(super) fn plugin_cell_lookup(
        &self,
        entry: &Entry,
        def: &PluginColumnContribution,
    ) -> Option<CellLookup> {
        if !arke_plugins::column_matches(&def.column, entry.is_dir_like(), entry_extension(entry)) {
            return None;
        }
        let dir = &self.model.as_ref()?.path;
        let key = cell_key(
            dir,
            entry,
            &def.plugin_id,
            &def.plugin_version,
            &def.column.id,
        );
        Some(self.plugin_columns.lookup(&key))
    }

    /// 条目上的插件徽章值（按声明顺序）。
    pub(super) fn plugin_badges_for(&self, entry: &Entry) -> Vec<CellBadge> {
        let Some(model) = self.model.as_ref() else {
            return Vec::new();
        };
        let ext = entry_extension(entry);
        let is_dir = entry.is_dir_like();
        let mut out = Vec::new();
        for badge in &self.plugin_columns.badges {
            if !arke_plugins::badge_matches(&badge.badge, is_dir, ext) {
                continue;
            }
            let key = cell_key(
                &model.path,
                entry,
                &badge.plugin_id,
                &badge.plugin_version,
                &badge.badge.id,
            );
            if let CellLookup::Value(value) = self.plugin_columns.lookup(&key)
                && let Some(badge) = value.badge
                && !badge.text.trim().is_empty()
            {
                out.push(badge);
            }
        }
        out
    }

    /// 列表行与图标视图里的插件徽章元素。
    pub(super) fn plugin_badge_elements(&self, entry: &Entry) -> Vec<AnyElement> {
        self.plugin_badges_for(entry)
            .into_iter()
            .take(3)
            .map(|badge| badge_chip(&badge))
            .collect()
    }

    /// 测试：插件列单元格的展示文本（`None` 表示未匹配当前条目）。
    #[cfg(test)]
    pub(crate) fn plugin_cell_text_for_test(
        &self,
        name: &str,
        plugin_id: &str,
        column_id: &str,
    ) -> Option<String> {
        let entry = self
            .view()?
            .iter()
            .find(|e| &*e.name == name)?
            .clone();
        let def = self
            .plugin_columns
            .columns
            .iter()
            .find(|c| c.plugin_id == plugin_id && c.column.id == column_id)?;
        match self.plugin_cell_lookup(&entry, def)? {
            CellLookup::Value(value) => Some(value.display),
            CellLookup::Failed => Some("\u{2014}".to_owned()),
            CellLookup::Loading | CellLookup::Missing => Some("\u{2026}".to_owned()),
        }
    }

    /// 测试：条目当前求得的插件徽章文本。
    #[cfg(test)]
    pub(crate) fn plugin_badges_for_test(&self, name: &str) -> Vec<String> {
        self.view()
            .and_then(|view| {
                view.iter()
                    .find(|e| &*e.name == name)
                    .map(|entry| {
                        self.plugin_badges_for(entry)
                            .into_iter()
                            .map(|b| b.text)
                            .collect()
                    })
            })
            .unwrap_or_default()
    }
}

/// 语义色调映射：中性 / 信息 / 成功 / 警告 / 错误（未知色调按中性处理）。
fn tone_color(tone: &str) -> gpui::Rgba {
    match tone.trim().to_ascii_lowercase().as_str() {
        "info" => theme::signal(),
        "success" => theme::synced(),
        "warning" => theme::diff_changed(),
        "error" => theme::danger(),
        _ => theme::text_muted(),
    }
}

/// 渲染一个插件状态徽章：短文字 + 语义色调 + 悬停提示。
pub(super) fn badge_chip(badge: &CellBadge) -> AnyElement {
    let mut text: String = badge.text.trim().chars().take(16).collect();
    if badge.text.trim().chars().count() > 16 {
        text.push('\u{2026}');
    }
    let color = tone_color(&badge.tone);
    let tooltip = badge.tooltip.trim().to_owned();
    let selector = format!("plugin-badge-{text}");
    let chip_id = SharedString::from(format!("plugin-badge-{}-{text}", badge.tone));
    let chip = div()
        .id(chip_id)
        .debug_selector(move || selector)
        .flex_none()
        .px(px(5.))
        .h(px(16.))
        .flex()
        .items_center()
        .rounded(theme::r_8())
        .border_1()
        .border_color(theme::diff_wash(color))
        .bg(theme::diff_wash(color))
        .text_size(theme::fs_11())
        .text_color(color)
        .line_clamp(1)
        .child(SharedString::from(text));
    if tooltip.is_empty() {
        chip.into_any_element()
    } else {
        chip.tooltip_below(SharedString::from(tooltip))
            .into_any_element()
    }
}