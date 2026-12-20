//! 插件侧边面板：声明式 UI 树的原生 GPUI 渲染器、宿主状态与生命周期。
//!
//! - 面板入口来自已启用插件的 `[[contributions.ui]]`，停靠在右侧辅助面板区，
//!   宽度与展开状态通过设置跨重启记忆。
//! - 惰性激活：只有面板展开可见时才调用 `render-panel`；关闭后取消在途调用并停止推送上下文。
//! - 目录 / 选中项变化时只读上下文摘要按 100 ms 节流推送并刷新面板。
//! - 单次 `render-panel` / `handle-event` 限时 2 s 且可取消；Trap、超时或非法 UI 树只在
//!   该面板内显示错误恢复卡片与「重新加载」按钮。
//! - 所有交互事件异步回传给插件并应用返回的新树与宿主意图。

use std::collections::HashMap;
use std::ops::Range;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc};
use std::time::{Duration, Instant};

use arke_core::NavKind;
use arke_plugins::ui::{
    ButtonStyle, Dock, Gap, ListItem, TextSize, Tone, TreeItem, UiElement, UiEvent, UiEventKind,
    UiIcon, UiIntent, UiResponse, UiTree, sanitize_icon,
};
use gpui::prelude::*;
use gpui::{
    AnyElement, App, ClickEvent, Context, CursorStyle, Entity, Focusable, IntoElement,
    MouseDownEvent, MouseMoveEvent, Pixels, Rgba, SharedString, Subscription, Task,
    UniformListScrollHandle, Window, div, px, svg, uniform_list,
};
use rust_i18n::t;

use crate::a11y::A11yExt;
use crate::assets::Icon;
use crate::plugin_ui::svg_cache::register_plugin_svg;
use crate::plugins::{PluginService, PluginUiContribution};
use crate::settings::{Settings, SettingsStore};
use crate::splitter::{DragEnd, Splitter};
use crate::text_input::{InputEvent, TextInput};
use crate::theme;
use crate::workspace::Workspace;

/// 面板默认宽度（100% 缩放下的像素）。
const PANEL_W_DEFAULT: f32 = 288.;
/// 面板最小宽度。
const PANEL_W_MIN: f32 = 200.;
/// 面板最大宽度。
const PANEL_W_MAX: f32 = 640.;
/// 当前目录 / 选中项变化后向插件推送上下文的最小间隔。
const CONTEXT_THROTTLE: Duration = Duration::from_millis(100);
/// 文本输入防抖时长。
const INPUT_DEBOUNCE: Duration = Duration::from_millis(200);

/// 清洗后内联 SVG 图标的静态资源缓存（供 [`crate::assets::Assets`] 按路径读取）。
pub(crate) mod svg_cache {
    use std::collections::HashMap;
    use std::hash::{Hash, Hasher};
    use std::sync::OnceLock;

    use gpui::SharedString;
    use parking_lot::RwLock;

    /// 路径到已清洗 SVG 字节的映射。
    static PLUGIN_SVG: OnceLock<RwLock<HashMap<String, &'static [u8]>>> = OnceLock::new();

    /// 注册一个已清洗的内联 SVG，返回可供 `svg().path(...)` 使用的资源路径。
    pub(crate) fn register_plugin_svg(svg: &str) -> SharedString {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        svg.hash(&mut hasher);
        let hash = hasher.finish();
        let path = format!("pluginui/{hash:016x}.svg");
        let map = PLUGIN_SVG.get_or_init(|| RwLock::new(HashMap::new()));
        if !map.read().contains_key(&path) {
            let leaked: &'static [u8] = Box::leak(svg.as_bytes().to_vec().into_boxed_slice());
            map.write().insert(path.clone(), leaked);
        }
        path.into()
    }

    /// 按资源路径取回插件图标 SVG；未知路径返回 `None`。
    pub(crate) fn plugin_svg_source(path: &str) -> Option<std::borrow::Cow<'static, [u8]>> {
        let map = PLUGIN_SVG.get()?;
        let guard = map.read();
        guard
            .get(path)
            .copied()
            .map(std::borrow::Cow::Borrowed)
    }
}

/// 一个可打开插件面板的入口信息。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PanelEntry {
    /// 插件 ID。
    pub(crate) plugin_id: String,
    /// 插件显示名。
    pub(crate) plugin_name: String,
    /// 面板 ID。
    pub(crate) panel_id: String,
    /// 面板标题。
    pub(crate) title: String,
    /// 清洗后的图标（图标名或内联 SVG）。
    pub(crate) icon: Option<UiIcon>,
    /// 停靠区域。
    pub(crate) dock: Dock,
    /// 排序权重。
    pub(crate) order: i32,
}

impl PanelEntry {
    /// 面板在设置中保存的稳定键：`<plugin_id>:<panel_id>`。
    pub(crate) fn key(&self) -> String {
        format!("{}:{}", self.plugin_id, self.panel_id)
    }

    /// 由插件贡献点构建入口（图标再次清洗，双重保险）。
    fn from_contribution(contribution: PluginUiContribution) -> Self {
        let icon = contribution.ui.icon.as_deref().and_then(sanitize_icon);
        Self {
            plugin_id: contribution.plugin_id,
            plugin_name: contribution.plugin_name,
            panel_id: contribution.ui.id,
            title: contribution.ui.title,
            icon,
            dock: contribution.ui.dock,
            order: contribution.ui.order,
        }
    }
}

/// 当前已启用插件声明的全部面板入口（按停靠区、order、插件名排序）。
pub(crate) fn panel_entries(cx: &App) -> Vec<PanelEntry> {
    let Some(service) = PluginService::global(cx) else {
        return Vec::new();
    };
    let mut entries: Vec<PanelEntry> = service
        .contributions()
        .ui
        .into_iter()
        .map(PanelEntry::from_contribution)
        .collect();
    entries.sort_by(|a, b| {
        let rank = |dock: Dock| match dock {
            Dock::Left => 0u8,
            Dock::Right => 1,
        };
        rank(a.dock)
            .cmp(&rank(b.dock))
            .then(a.order.cmp(&b.order))
            .then_with(|| a.plugin_name.cmp(&b.plugin_name))
            .then_with(|| a.panel_id.cmp(&b.panel_id))
    });
    entries
}

/// 宿主按 `(plugin_id, panel_id, widget_id)` 保存的控件本地状态。
pub(crate) struct WidgetState {
    /// 文本输入框实体（保留光标与选区）。
    pub(crate) input: Option<Entity<TextInput>>,
    /// 文本输入事件订阅。
    pub(crate) input_sub: Option<Subscription>,
    /// 文本输入防抖任务。
    pub(crate) input_debounce: Option<Task<()>>,
    /// 防抖期间待发送的文本。
    pub(crate) input_pending: Option<String>,
    /// 最近一次已发送给插件的文本。
    pub(crate) input_sent: String,
    /// 列表虚拟滚动手柄。
    pub(crate) list_scroll: UniformListScrollHandle,
    /// 树虚拟滚动手柄。
    pub(crate) tree_scroll: UniformListScrollHandle,
}

impl WidgetState {
    fn new() -> Self {
        Self {
            input: None,
            input_sub: None,
            input_debounce: None,
            input_pending: None,
            input_sent: String::new(),
            list_scroll: UniformListScrollHandle::new(),
            tree_scroll: UniformListScrollHandle::new(),
        }
    }
}

/// 当前展开面板的会话状态（树、错误、加载状态与取消令牌）。
pub(crate) struct PanelSession {
    /// `plugin_id:panel_id`。
    pub(crate) key: String,
    /// 插件 ID。
    pub(crate) plugin_id: String,
    /// 面板 ID。
    pub(crate) panel_id: String,
    /// 最近一次成功渲染的 UI 树。
    pub(crate) tree: Option<UiTree>,
    /// 最近一次调用失败的原因（存在时显示错误恢复卡片）。
    pub(crate) error: Option<String>,
    /// 是否正在等待首次渲染。
    pub(crate) loading: bool,
    /// 当前调用的取消令牌。
    pub(crate) cancel: Arc<AtomicBool>,
    /// 递增票据：过期结果被丢弃。
    pub(crate) ticket: u64,
}

impl PanelSession {
    fn new(plugin_id: &str, panel_id: &str) -> Self {
        Self {
            key: format!("{plugin_id}:{panel_id}"),
            plugin_id: plugin_id.to_owned(),
            panel_id: panel_id.to_owned(),
            tree: None,
            error: None,
            loading: true,
            cancel: Arc::new(AtomicBool::new(false)),
            ticket: 0,
        }
    }
}

/// 工作区里的插件面板宿主状态。
#[derive(Default)]
pub(crate) struct PanelHost {
    /// 面板是否展开。
    pub(crate) open: bool,
    /// 当前面板键（`plugin_id:panel_id`）。
    pub(crate) active_key: Option<String>,
    /// 是否正在拖动分隔线调整宽度。
    pub(crate) resizing: bool,
    /// 拖动中的实时宽度（100% 缩放下的像素），结束后写回设置。
    pub(crate) live_width: Option<f32>,
    /// 当前面板会话。
    pub(crate) session: Option<PanelSession>,
    /// 最近一次推送给插件的上下文 JSON。
    pub(crate) pushed_ctx: Option<String>,
    /// 节流期间待推送的最新上下文 JSON。
    pub(crate) pending_ctx: Option<String>,
    /// 最近一次发起渲染的时间（用于节流）。
    pub(crate) last_render_at: Option<Instant>,
    /// 节流定时任务。
    pub(crate) timer: Option<Task<()>>,
    /// 在途的面板调用任务（render / handle-event）。
    pub(crate) inflight: Option<Task<()>>,
    /// 按 `(plugin_id, panel_id, widget_id)` 保存的控件状态。
    pub(crate) widgets: HashMap<(String, String, String), WidgetState>,
    /// 实际发起 `render-panel` 的次数（诊断与测试）。
    pub(crate) render_calls: u64,
}

impl PanelHost {
    /// 从设置恢复展开状态与当前面板。
    pub(crate) fn from_settings(settings: &Settings) -> Self {
        let active_key = settings.plugin_panel_active.clone();
        let open = settings.plugin_panel_open && active_key.is_some();
        Self {
            open,
            active_key,
            ..Self::default()
        }
    }

    /// 取消在途调用并丢弃会话。
    fn cancel_session(&mut self) {
        if let Some(session) = &self.session {
            session.cancel.store(true, Ordering::SeqCst);
        }
        self.inflight = None;
        self.timer = None;
    }
}

/// 把受限图标名映射到宿主主题图标。
fn icon_from_name(name: &str) -> Icon {
    match name {
        "bolt" => Icon::Bolt,
        "chart" => Icon::Compare,
        "clock" => Icon::Clock,
        "clipboard" => Icon::Paste,
        "code" => Icon::FtCode,
        "eye" | "preview" => Icon::Preview,
        "file" | "note" => Icon::FtText,
        "filter" => Icon::Sort,
        "folder" => Icon::Folder,
        "grid" => Icon::ViewGrid,
        "home" => Icon::KfHome,
        "info" => Icon::Info,
        "link" => Icon::Link,
        "list" => Icon::ViewList,
        "lock" | "shield" => Icon::Lock,
        "plus" => Icon::Plus,
        "refresh" => Icon::Refresh,
        "search" => Icon::Search,
        "settings" | "tool" => Icon::Settings,
        "shelf" => Icon::Shelf,
        "sidebar" => Icon::Sidebar,
        "star" | "tag" => Icon::Pin,
        "tabs-side" => Icon::TabsSide,
        "terminal" => Icon::Terminal,
        "trash" => Icon::Trash,
        _ => Icon::Window,
    }
}

/// 渲染面板 / 控件图标：内联 SVG 走静态资源缓存，图标名映射宿主图标，缺省用窗口图标。
fn icon_element(icon: Option<&UiIcon>, size: Pixels, color: Rgba) -> AnyElement {
    match icon {
        Some(UiIcon::Svg(svg_text)) => svg()
            .path(register_plugin_svg(svg_text))
            .size(size)
            .flex_none()
            .text_color(color)
            .into_any_element(),
        Some(UiIcon::Name(name)) => svg()
            .path(icon_from_name(name).path())
            .size(size)
            .flex_none()
            .text_color(color)
            .into_any_element(),
        None => svg()
            .path(Icon::Window.path())
            .size(size)
            .flex_none()
            .text_color(color)
            .into_any_element(),
    }
}

/// 色调语义到主题令牌的映射。
fn tone_color(tone: Tone) -> Rgba {
    match tone {
        Tone::Default => theme::text(),
        Tone::Muted => theme::text_muted(),
        Tone::Subtle => theme::text_subtle(),
        Tone::Signal => theme::signal(),
        Tone::Success => theme::synced(),
        Tone::Warning => theme::diff_changed(),
        Tone::Danger => theme::danger(),
    }
}

/// 字号语义到主题字号的映射。
fn text_size_px(size: TextSize) -> Pixels {
    match size {
        TextSize::Small => theme::fs_12(),
        TextSize::Body => theme::fs_14(),
        TextSize::Subtitle => theme::fs_15(),
        TextSize::Title => theme::fs_20(),
    }
}

/// 间距语义到主题间距的映射。
fn gap_px(gap: Gap) -> Pixels {
    match gap {
        Gap::None => px(0.),
        Gap::Xs => theme::s_2(),
        Gap::Sm => theme::s_4(),
        Gap::Md => theme::s_12(),
        Gap::Lg => theme::s_16(),
    }
}

/// 面板入口的调试选择器。
fn entry_selector(kind: &str, plugin_id: &str, panel_id: &str) -> String {
    format!("{kind}:{plugin_id}:{panel_id}")
}

/// 控件调试选择器。
fn widget_selector(plugin_id: &str, panel_id: &str, widget_id: &str) -> String {
    format!("plugin-widget:{plugin_id}:{panel_id}:{widget_id}")
}

/// 校验 `NavigateTo` 的目标路径：拒绝空路径、相对路径、`..` 穿越与 NUL。
fn validate_nav_path(raw: &str) -> Option<PathBuf> {
    if raw.trim().is_empty() || raw.contains('\0') {
        return None;
    }
    let path = PathBuf::from(raw);
    // 远程地址（sftp://、webdav://）按原样交给资源管理器解析。
    if arke_core::remote::is_remote(&path) || raw.contains("://") {
        if raw.contains("..") {
            return None;
        }
        return Some(path);
    }
    if !path.is_absolute() {
        return None;
    }
    if path
        .components()
        .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return None;
    }
    Some(path)
}

impl Workspace {
    /// 面板只读上下文摘要 JSON：当前目录、选中路径与主题深浅。
    pub(crate) fn plugin_panel_context(&self, cx: &App) -> String {
        let view = self.active_view().clone();
        let explorer = view.read(cx);
        let dir = explorer.current_path().map(Path::to_path_buf);
        let dir_text = dir
            .as_ref()
            .map_or_else(String::new, |p| p.to_string_lossy().into_owned());
        let selected: Vec<String> = explorer
            .selection
            .names()
            .map(|name| match &dir {
                Some(folder) => folder.join(name.as_ref()).to_string_lossy().into_owned(),
                None => name.to_string(),
            })
            .collect();
        let dark = theme::is_dark();
        serde_json::json!({
            "dir": dir_text,
            "selected": selected,
            "dark": dark,
            "theme": if dark { "dark" } else { "light" },
        })
        .to_string()
    }

    /// 切换某个插件面板：已展开同一面板则收起，否则展开并立即触发首次渲染。
    pub(crate) fn toggle_plugin_panel(
        &mut self,
        plugin_id: &str,
        panel_id: &str,
        cx: &mut Context<Self>,
    ) {
        let key = format!("{plugin_id}:{panel_id}");
        if self.plugin_ui.open && self.plugin_ui.active_key.as_deref() == Some(key.as_str()) {
            self.close_plugin_panel(cx);
            return;
        }
        self.plugin_ui.cancel_session();
        self.plugin_ui.open = true;
        self.plugin_ui.active_key = Some(key.clone());
        self.plugin_ui.pushed_ctx = None;
        self.plugin_ui.pending_ctx = None;
        self.plugin_ui.last_render_at = None;
        self.plugin_ui.session = Some(PanelSession::new(plugin_id, panel_id));
        let store = SettingsStore::global(cx);
        let saved_key = key;
        store.update(cx, |s, cx| {
            s.update(
                |st| {
                    st.plugin_panel_open = true;
                    st.plugin_panel_active = Some(saved_key.clone());
                },
                cx,
            );
        });
        let ctx_json = self.plugin_panel_context(cx);
        self.start_plugin_render(ctx_json, cx);
        cx.notify();
    }

    /// 收起当前插件面板：取消在途调用并停止推送上下文。
    pub(crate) fn close_plugin_panel(&mut self, cx: &mut Context<Self>) {
        self.plugin_ui.open = false;
        self.plugin_ui.cancel_session();
        self.plugin_ui.session = None;
        self.plugin_ui.pending_ctx = None;
        self.plugin_ui.pushed_ctx = None;
        let active = self.plugin_ui.active_key.clone();
        let store = SettingsStore::global(cx);
        store.update(cx, |s, cx| {
            s.update(
                |st| {
                    st.plugin_panel_open = false;
                    st.plugin_panel_active = active;
                },
                cx,
            );
        });
        cx.notify();
    }

    /// 每帧同步面板上下文：面板仅展开时触发，节流约 100 ms 后刷新。
    pub(crate) fn sync_plugin_panel(&mut self, cx: &mut Context<Self>) {
        if !self.plugin_ui.open {
            return;
        }
        let Some(key) = self.plugin_ui.active_key.clone() else {
            return;
        };
        if self.plugin_ui.session.as_ref().is_none_or(|s| s.key != key) {
            let Some(entry) = panel_entries(cx).into_iter().find(|e| e.key() == key) else {
                // 插件已卸载或禁用：安静收起，不影响主界面。
                self.plugin_ui.open = false;
                self.plugin_ui.cancel_session();
                self.plugin_ui.session = None;
                return;
            };
            self.plugin_ui.session = Some(PanelSession::new(&entry.plugin_id, &entry.panel_id));
            self.plugin_ui.pushed_ctx = None;
            self.plugin_ui.last_render_at = None;
        }
        let ctx_json = self.plugin_panel_context(cx);
        if self.plugin_ui.pushed_ctx.as_deref() == Some(ctx_json.as_str()) {
            return;
        }
        let due = self
            .plugin_ui
            .last_render_at
            .is_none_or(|at| at.elapsed() >= CONTEXT_THROTTLE);
        if due {
            self.start_plugin_render(ctx_json, cx);
            return;
        }
        self.plugin_ui.pending_ctx = Some(ctx_json);
        if self.plugin_ui.timer.is_none() {
            let wait = self.plugin_ui.last_render_at.map_or_else(
                || Duration::ZERO,
                |at| CONTEXT_THROTTLE.saturating_sub(at.elapsed()),
            );
            let task = cx.spawn(async move |this, cx| {
                cx.background_executor().timer(wait).await;
                let _ = this.update(cx, Self::flush_plugin_panel_ctx);
            });
            self.plugin_ui.timer = Some(task);
        }
    }

    /// 节流定时器到期：推送最新的待处理上下文并刷新面板。
    pub(crate) fn flush_plugin_panel_ctx(&mut self, cx: &mut Context<Self>) {
        self.plugin_ui.timer = None;
        if !self.plugin_ui.open {
            self.plugin_ui.pending_ctx = None;
            return;
        }
        if self.plugin_ui.pending_ctx.take().is_none() {
            return;
        }
        let ctx_json = self.plugin_panel_context(cx);
        if self.plugin_ui.pushed_ctx.as_deref() == Some(ctx_json.as_str()) {
            return;
        }
        self.start_plugin_render(ctx_json, cx);
    }

    /// 发起 `render-panel` 调用（后台线程，2 s 超时、可取消）。
    fn start_plugin_render(&mut self, ctx_json: String, cx: &mut Context<Self>) {
        let Some(session) = self.plugin_ui.session.as_mut() else {
            return;
        };
        session.cancel.store(true, Ordering::SeqCst);
        let cancel = Arc::new(AtomicBool::new(false));
        session.cancel = Arc::clone(&cancel);
        session.ticket += 1;
        let ticket = session.ticket;
        session.error = None;
        if session.tree.is_none() {
            session.loading = true;
        }
        let plugin_id = session.plugin_id.clone();
        let panel_id = session.panel_id.clone();
        let key = session.key.clone();
        let Some(service) = PluginService::global(cx) else {
            if let Some(session) = self.plugin_ui.session.as_mut() {
                session.loading = false;
                session.error = Some("plugin service unavailable".to_owned());
            }
            return;
        };
        self.plugin_ui.render_calls += 1;
        self.plugin_ui.pushed_ctx = Some(ctx_json.clone());
        self.plugin_ui.pending_ctx = None;
        self.plugin_ui.last_render_at = Some(Instant::now());
        let task = cx.spawn(async move |this, cx| {
            let worker = service;
            let cancel = Arc::clone(&cancel);
            let (pid, panel, ctx_text) = (plugin_id, panel_id, ctx_json);
            let result = cx
                .background_spawn(async move {
                    worker.render_panel_blocking(
                        &pid,
                        &panel,
                        &ctx_text,
                        arke_plugins::UI_CALL_TIMEOUT,
                        &cancel,
                    )
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.on_plugin_panel_result(&key, ticket, false, result, cx);
            });
        });
        self.plugin_ui.inflight = Some(task);
    }

    /// 重新加载当前面板（错误卡片上的「重新加载」，也会丢弃旧树重新渲染）。
    pub(crate) fn reload_plugin_panel(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.plugin_ui.session.as_mut() else {
            return;
        };
        session.cancel.store(true, Ordering::SeqCst);
        session.error = None;
        session.loading = true;
        session.tree = None;
        self.plugin_ui.pushed_ctx = None;
        self.plugin_ui.last_render_at = None;
        self.plugin_ui.pending_ctx = None;
        let ctx_json = self.plugin_panel_context(cx);
        self.start_plugin_render(ctx_json, cx);
        cx.notify();
    }

    /// 处理 `render-panel` / `handle-event` 的后台结果（丢弃过期票据）。
    ///
    /// `from_event` 为真时结果来自控件事件：新树不对应任何上下文快照，需让上下文同步
    /// （`pushed_ctx`）失效，否则上下文回到旧值时面板会停在事件树而不再刷新。
    fn on_plugin_panel_result(
        &mut self,
        key: &str,
        ticket: u64,
        from_event: bool,
        result: arke_plugins::PluginResult<UiResponse>,
        cx: &mut Context<Self>,
    ) {
        let mut intents = Vec::new();
        let mut invalidate_ctx = false;
        {
            let Some(session) = self.plugin_ui.session.as_mut() else {
                return;
            };
            if session.key != key || session.ticket != ticket {
                return;
            }
            match result {
                Ok(response) => {
                    session.loading = false;
                    session.error = None;
                    if let Some(tree) = response.tree {
                        session.tree = Some(tree);
                    }
                    // 只有会改变上下文（目录/选中）的意图才让 `pushed_ctx` 失效：纯树更新
                    // 不应触发下一帧的额外重渲染，否则会把事件返回的树立刻冲掉。
                    invalidate_ctx = from_event
                        && response.intents.iter().any(|intent| {
                            matches!(
                                intent,
                                UiIntent::NavigateTo { .. } | UiIntent::SelectFiles { .. }
                            )
                        });
                    intents = response.intents;
                }
                Err(arke_plugins::PluginError::Cancelled(_)) => return,
                Err(err) => {
                    session.loading = false;
                    session.error = Some(err.to_string());
                    log::warn!("plugin panel {key} failed: {err}");
                }
            }
        }
        if invalidate_ctx {
            self.plugin_ui.pushed_ctx = None;
        }
        for intent in intents {
            self.apply_plugin_intent(intent, cx);
        }
        cx.notify();
    }

    /// 异步把控件事件发给插件并应用返回的新树。
    pub(crate) fn send_plugin_event(
        &mut self,
        plugin_id: &str,
        panel_id: &str,
        widget_id: &str,
        kind: UiEventKind,
        payload: &str,
        cx: &mut Context<Self>,
    ) {
        if !self.plugin_ui.open {
            return;
        }
        let key = format!("{plugin_id}:{panel_id}");
        let event_json = match UiEvent::new(widget_id.to_owned(), kind, payload.to_owned()).to_json()
        {
            Ok(json) => json,
            Err(err) => {
                log::warn!("plugin panel event serialize failed: {err}");
                return;
            }
        };
        let Some(session) = self
            .plugin_ui
            .session
            .as_mut()
            .filter(|s| s.key == key)
        else {
            return;
        };
        session.cancel.store(true, Ordering::SeqCst);
        let cancel = Arc::new(AtomicBool::new(false));
        session.cancel = Arc::clone(&cancel);
        session.ticket += 1;
        let ticket = session.ticket;
        let Some(service) = PluginService::global(cx) else {
            if let Some(session) = self.plugin_ui.session.as_mut() {
                session.error = Some("plugin service unavailable".to_owned());
            }
            cx.notify();
            return;
        };
        let (pid, panel) = (plugin_id.to_owned(), panel_id.to_owned());
        let task = cx.spawn(async move |this, cx| {
            let worker = service;
            let cancel = Arc::clone(&cancel);
            let (pid, panel, event) = (pid, panel, event_json);
            let result = cx
                .background_spawn(async move {
                    worker.handle_panel_event_blocking(
                        &pid,
                        &panel,
                        &event,
                        arke_plugins::UI_CALL_TIMEOUT,
                        &cancel,
                    )
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.on_plugin_panel_result(&key, ticket, true, result, cx);
            });
        });
        self.plugin_ui.inflight = Some(task);
        cx.notify();
    }

    /// 应用插件返回的宿主意图。
    pub(crate) fn apply_plugin_intent(&mut self, intent: UiIntent, cx: &mut Context<Self>) {
        match intent {
            UiIntent::NavigateTo { path } => {
                let Some(target) = validate_nav_path(&path) else {
                    log::warn!("plugin panel NavigateTo rejected: {path}");
                    return;
                };
                let view = self.active_view().clone();
                view.update(cx, |explorer, cx| explorer.navigate(target, NavKind::New, cx));
            }
            UiIntent::SelectFiles { paths } => {
                let mut valid: Vec<PathBuf> = paths
                    .iter()
                    .filter_map(|raw| validate_nav_path(raw))
                    .collect();
                if let Some(first) = valid.first().and_then(|p| p.parent()).map(Path::to_path_buf) {
                    let names: Vec<Arc<str>> = valid
                        .iter()
                        .filter_map(|p| {
                            if p.parent() == Some(first.as_path()) {
                                p.file_name().map(|n| Arc::from(n.to_string_lossy().as_ref()))
                            } else {
                                None
                            }
                        })
                        .collect();
                    valid.clear();
                    if !names.is_empty() {
                        let view = self.active_view().clone();
                        let handled = view.update(cx, |explorer, cx| {
                            explorer.select_in_folder(&first, names.clone(), cx)
                        });
                        if !handled {
                            view.update(cx, |explorer, cx| {
                                explorer.navigate_selecting_all(first, NavKind::New, names, cx);
                            });
                        }
                    }
                }
            }
            UiIntent::Notify { message } => {
                let view = self.active_view().clone();
                view.update(cx, |explorer, cx| explorer.show_notice(message, cx));
            }
            UiIntent::CopyText { text } => {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
            }
        }
    }

    /// 拖动面板分隔线：右下角为锚点计算宽度并实时更新。
    fn drag_plugin_panel(&mut self, x: Pixels, window: &Window, cx: &mut Context<Self>) {
        let base = f32::from(window.viewport_size().width - x) * 100. / theme::scale_pct() as f32;
        let base = base.clamp(PANEL_W_MIN, PANEL_W_MAX);
        if self.plugin_ui.live_width != Some(base) {
            self.plugin_ui.live_width = Some(base);
            cx.notify();
        }
    }

    /// 拖动结束：把实时宽度写回设置（跨重启记忆）。
    fn finish_plugin_panel_drag(&mut self, cx: &mut Context<Self>) {
        if !std::mem::take(&mut self.plugin_ui.resizing) {
            return;
        }
        if let Some(width) = self.plugin_ui.live_width.take() {
            let store = SettingsStore::global(cx);
            store.update(cx, |s, cx| s.update(|st| st.plugin_panel_width = width, cx));
        }
        cx.notify();
    }

    /// 双击分隔线：恢复默认面板宽度。
    fn reset_plugin_panel_width(&mut self, cx: &mut Context<Self>) {
        self.plugin_ui.live_width = None;
        let store = SettingsStore::global(cx);
        store.update(cx, |s, cx| s.update(|st| st.plugin_panel_width = 0., cx));
        cx.notify();
    }

    /// 当前面板宽度（像素，按界面缩放换算）。
    fn plugin_panel_width_px(&self, cx: &mut App) -> Pixels {
        let saved = SettingsStore::global(cx)
            .read(cx)
            .settings
            .plugin_panel_width;
        let base = self
            .plugin_ui
            .live_width
            .unwrap_or(if saved > 0. { saved } else { PANEL_W_DEFAULT })
            .clamp(PANEL_W_MIN, PANEL_W_MAX);
        theme::scaled_px(base)
    }

    /// 侧边栏底部的插件面板入口按钮（无面板时返回空列表，布局与原来一致）。
    pub(crate) fn render_plugin_sidebar_entries(
        &self,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let entries = panel_entries(cx);
        if entries.is_empty() {
            return Vec::new();
        }
        let open_key = self
            .plugin_ui
            .open
            .then(|| self.plugin_ui.active_key.clone())
            .flatten();
        entries
            .into_iter()
            .map(|entry| {
                let active = open_key.as_deref() == Some(entry.key().as_str());
                let pid = entry.plugin_id.clone();
                let panel = entry.panel_id.clone();
                let selector = entry_selector("plugin-panel-entry", &entry.plugin_id, &entry.panel_id);
                let id = SharedString::from(selector.as_str());
                let title = entry.title.clone();
                div()
                    .id(id)
                    .debug_selector(move || selector)
                    .a11y_button(entry.title.clone())
                    .aria_selected(active)
                    .flex_none()
                    .h(theme::h_row_side())
                    .mx(theme::s_8())
                    .mb(theme::s_2())
                    .pl(theme::s_8())
                    .flex()
                    .items_center()
                    .gap(theme::s_8())
                    .rounded(theme::r_8())
                    .cursor_pointer()
                    .when(active, |d| {
                        d.bg(theme::selection()).text_color(theme::text())
                    })
                    .when(!active, |d| {
                        d.text_color(theme::text_muted())
                            .hover(|s| s.bg(theme::wash()).text_color(theme::text()))
                    })
                    .child(icon_element(
                        entry.icon.as_ref(),
                        theme::icon(),
                        if active {
                            theme::text()
                        } else {
                            theme::text_subtle()
                        },
                    ))
                    .child(div().flex_1().min_w_0().truncate().child(title))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _window, cx| {
                        this.toggle_plugin_panel(&pid, &panel, cx);
                    }))
                    .into_any_element()
            })
            .collect()
    }

    /// 折叠图标栏里的插件面板入口按钮（位于设置按钮上方）。
    pub(crate) fn render_plugin_rail_entries(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let entries = panel_entries(cx);
        if entries.is_empty() {
            return Vec::new();
        }
        let open_key = self
            .plugin_ui
            .open
            .then(|| self.plugin_ui.active_key.clone())
            .flatten();
        entries
            .into_iter()
            .map(|entry| {
                let active = open_key.as_deref() == Some(entry.key().as_str());
                let pid = entry.plugin_id.clone();
                let panel = entry.panel_id.clone();
                let selector = entry_selector("plugin-panel-rail", &entry.plugin_id, &entry.panel_id);
                let id = SharedString::from(selector.as_str());
                let title = entry.title.clone();
                div()
                    .id(id)
                    .debug_selector(move || selector)
                    .a11y_button(entry.title.clone())
                    .aria_selected(active)
                    .relative()
                    .size(theme::h_ctl())
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(theme::r_8())
                    .cursor_pointer()
                    .when(active, |d| d.bg(theme::selection()))
                    .when(!active, |d| d.hover(|s| s.bg(theme::wash())))
                    .child(icon_element(
                        entry.icon.as_ref(),
                        theme::icon(),
                        if active {
                            theme::text()
                        } else {
                            theme::text_muted()
                        },
                    ))
                    .tooltip(crate::workspace::tooltip(title))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _window, cx| {
                        this.toggle_plugin_panel(&pid, &panel, cx);
                    }))
                    .into_any_element()
            })
            .collect()
    }

    /// 右侧辅助面板区：分隔线 + 面板容器；面板未展开或无可用面板时返回 `None`。
    pub(crate) fn render_plugin_panel(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.plugin_ui.open {
            return None;
        }
        let key = self.plugin_ui.active_key.clone()?;
        let entries = panel_entries(cx);
        let entry = entries.into_iter().find(|e| e.key() == key)?;
        let width = self.plugin_panel_width_px(cx);

        let hit = div()
            .flex_none()
            .w(px(6.))
            .h_full()
            .flex()
            .justify_center();
        let line = div().w(px(1.)).h_full().bg(theme::line());
        let handle = Splitter::new("plugin-panel-edge", CursorStyle::ResizeColumn)
            .dragging(self.plugin_ui.resizing)
            .on_start(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                this.plugin_ui.resizing = true;
                cx.notify();
            }))
            .on_double_click(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                this.reset_plugin_panel_width(cx);
            }))
            .on_drag(cx.listener(
                |this, e: &MouseMoveEvent, window, cx| {
                    this.drag_plugin_panel(e.position.x, window, cx);
                },
            ))
            .on_end(cx.listener(|this, _: &DragEnd, _, cx| {
                this.finish_plugin_panel_drag(cx);
            }))
            .render(hit, line)
            .into_any_element();

        let header = Self::render_plugin_panel_header(&entry, cx);
        let body = self.render_plugin_panel_body(&entry, window, cx);
        let close_selector = entry_selector("plugin-panel", &entry.plugin_id, &entry.panel_id);
        let panel_id = SharedString::from(close_selector.as_str());
        let panel = div()
            .id(panel_id)
            .debug_selector(move || close_selector)
            .w(width)
            .flex_none()
            .h_full()
            .min_w_0()
            .flex()
            .flex_col()
            .bg(theme::paper())
            .border_l_1()
            .border_color(theme::line())
            .child(header)
            .child(body)
            .into_any_element();
        Some(
            div()
                .debug_selector(|| "plugin-panel-dock".to_owned())
                .flex()
                .flex_none()
                .h_full()
                .min_h_0()
                .child(handle)
                .child(panel)
                .into_any_element(),
        )
    }

    /// 面板标题栏：图标、标题与关闭按钮。
    fn render_plugin_panel_header(entry: &PanelEntry, cx: &mut Context<Self>) -> AnyElement {
        let close_selector = entry_selector("plugin-panel-close", &entry.plugin_id, &entry.panel_id);
        div()
            .flex_none()
            .h(theme::h_bar())
            .px(theme::s_12())
            .flex()
            .items_center()
            .gap(theme::s_8())
            .border_b_1()
            .border_color(theme::line())
            .child(icon_element(
                entry.icon.as_ref(),
                theme::icon(),
                theme::text_muted(),
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(theme::fs_14())
                    .font_weight(theme::FW_STRONG)
                    .text_color(theme::text())
                    .child(entry.title.clone()),
            )
            .child({
                let close_id = SharedString::from(close_selector.as_str());
                div()
                    .id(close_id)
                    .debug_selector(move || close_selector)
                    .a11y_button(t!("plugin_panel.close").into_owned())
                    .size(theme::h_ctl_sm())
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(theme::r_8())
                    .cursor_pointer()
                    .hover(|s| s.bg(theme::wash_strong()))
                    .child(
                        svg()
                            .path(Icon::Close.path())
                            .size(theme::icon_sm())
                            .text_color(theme::text_muted()),
                    )
                    .on_click(cx.listener(move |this, _: &ClickEvent, _window, cx| {
                        this.close_plugin_panel(cx);
                    }))
            })
            .into_any_element()
    }

    /// 面板正文：错误恢复卡片 / 声明式 UI 树 / 加载占位。
    #[allow(
        clippy::too_many_lines,
        reason = "error card, tree host and loading state share one panel body"
    )]
    fn render_plugin_panel_body(
        &mut self,
        entry: &PanelEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        enum Body {
            Error(String),
            Tree(UiTree),
            Loading,
        }
        let body = match self.plugin_ui.session.as_ref() {
            Some(session) if session.error.is_some() => {
                Body::Error(session.error.clone().unwrap_or_default())
            }
            Some(session) if session.tree.is_some() => {
                Body::Tree(session.tree.clone().unwrap_or_else(|| UiTree {
                    version: arke_plugins::ui::UI_TREE_VERSION,
                    roots: Vec::new(),
                    nodes: Vec::new(),
                }))
            }
            _ => Body::Loading,
        };
        match body {
            Body::Error(detail) => {
                let reload_selector = entry_selector("plugin-panel-reload", &entry.plugin_id, &entry.panel_id);
                div()
                    .id("plugin-panel-error")
                    .debug_selector(|| "plugin-panel-error".to_owned())
                    .flex_1()
                    .min_h_0()
                    .p(theme::s_16())
                    .flex()
                    .flex_col()
                    .gap(theme::s_8())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(theme::s_8())
                            .child(
                                svg()
                                    .path(Icon::Info.path())
                                    .size(theme::icon())
                                    .flex_none()
                                    .text_color(theme::danger()),
                            )
                            .child(
                                div()
                                    .text_size(theme::fs_14())
                                    .font_weight(theme::FW_STRONG)
                                    .text_color(theme::text())
                                    .child(t!("plugin_panel.error_title").into_owned()),
                            ),
                    )
                    .child(
                        div()
                            .text_size(theme::fs_12())
                            .text_color(theme::text_muted())
                            .child(t!("plugin_panel.error_hint").into_owned()),
                    )
                    .child(
                        div()
                            .text_size(theme::fs_12())
                            .text_color(theme::text_subtle())
                            .child(detail),
                    )
                    .child({
                        let reload_id = SharedString::from(reload_selector.as_str());
                        div()
                            .id(reload_id)
                            .debug_selector(move || reload_selector)
                            .a11y_button(t!("plugin_panel.reload").into_owned())
                            .mt(theme::s_4())
                            .h(theme::h_ctl_sm())
                            .px(theme::s_12())
                            .flex()
                            .items_center()
                            .rounded(theme::r_8())
                            .border_1()
                            .border_color(theme::line())
                            .bg(theme::surface())
                            .text_size(theme::fs_13())
                            .text_color(theme::text())
                            .cursor_pointer()
                            .hover(|s| s.bg(theme::wash()))
                            .child(t!("plugin_panel.reload").into_owned())
                            .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| {
                                this.reload_plugin_panel(cx);
                            }))
                    })
                    .into_any_element()
            }
            Body::Tree(tree) => div()
                .id("plugin-panel-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(self.render_ui_roots(entry, &tree, window, cx))
                .into_any_element(),
            Body::Loading => div()
                .id("plugin-panel-loading")
                .debug_selector(|| "plugin-panel-loading".to_owned())
                .flex_1()
                .min_h_0()
                .p(theme::s_16())
                .text_size(theme::fs_13())
                .text_color(theme::text_muted())
                .child(t!("plugin_panel.loading").into_owned())
                .into_any_element(),
        }
    }

    /// 渲染 UI 树的全部根节点。
    fn render_ui_roots(
        &mut self,
        entry: &PanelEntry,
        tree: &UiTree,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut column = div()
            .flex()
            .flex_col()
            .gap(theme::s_8())
            .p(theme::s_12())
            .w_full();
        for &root in &tree.roots {
            if let Some(element) = self.render_ui_node(entry, tree, root, window, cx) {
                column = column.child(element);
            }
        }
        column.into_any_element()
    }

    /// 递归渲染单个 UI 节点（深度已由校验器限制在 16 层内）。
    #[allow(
        clippy::too_many_lines,
        reason = "one exhaustive match over all controlled widgets keeps the protocol and theme tokens aligned"
    )]
    fn render_ui_node(
        &mut self,
        entry: &PanelEntry,
        tree: &UiTree,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let node = tree.nodes.get(ix)?.clone();
        let pid = entry.plugin_id.as_str();
        let panel_id = entry.panel_id.as_str();
        let element = match node {
            UiElement::Column {
                children, gap, ..
            } => {
                let mut column = div().flex().flex_col().gap(gap_px(gap)).w_full();
                for child in children {
                    if let Some(el) = self.render_ui_node(entry, tree, child, window, cx) {
                        column = column.child(el);
                    }
                }
                column.into_any_element()
            }
            UiElement::Row {
                children, gap, ..
            } => {
                let mut row = div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(gap_px(gap))
                    .w_full();
                for child in children {
                    if let Some(el) = self.render_ui_node(entry, tree, child, window, cx) {
                        row = row.child(el);
                    }
                }
                row.into_any_element()
            }
            UiElement::Section {
                title,
                children,
                gap,
                ..
            } => {
                let mut section = div()
                    .flex()
                    .flex_col()
                    .gap(gap_px(gap))
                    .w_full()
                    .p(theme::s_8())
                    .rounded(theme::r_8())
                    .border_1()
                    .border_color(theme::line())
                    .bg(theme::surface())
                    .child(
                        div()
                            .text_size(theme::fs_13())
                            .font_weight(theme::FW_STRONG)
                            .text_color(theme::text_muted())
                            .child(title),
                    );
                for child in children {
                    if let Some(el) = self.render_ui_node(entry, tree, child, window, cx) {
                        section = section.child(el);
                    }
                }
                section.into_any_element()
            }
            UiElement::Divider { .. } => div()
                .w_full()
                .h(px(1.))
                .flex_none()
                .bg(theme::line())
                .into_any_element(),
            UiElement::Spacer { size, .. } => div()
                .flex_none()
                .when_some(size, |d, size| {
                    d.h(theme::scaled_px(f32::from(size)))
                })
                .when(size_is_none(tree, ix), gpui::Styled::flex_1)
                .into_any_element(),
            UiElement::Text { text, size, tone, .. } => div()
                .text_size(text_size_px(size))
                .text_color(tone_color(tone))
                .when(matches!(size, TextSize::Title | TextSize::Subtitle), |d| {
                    d.font_weight(theme::FW_STRONG)
                })
                .child(text)
                .into_any_element(),
            UiElement::Icon { name, tone, .. } => {
                let icon = UiIcon::Name(name);
                icon_element(Some(&icon), theme::icon(), tone_color(tone))
            }
            UiElement::Badge { text, tone, .. } => div()
                .flex_none()
                .px(theme::s_8())
                .py(theme::s_2())
                .rounded(theme::R_FULL)
                .bg(theme::wash())
                .text_size(theme::fs_12())
                .text_color(tone_color(tone))
                .child(text)
                .into_any_element(),
            UiElement::KeyValue { key, value, .. } => div()
                .flex()
                .flex_row()
                .items_start()
                .gap(theme::s_8())
                .w_full()
                .child(
                    div()
                        .flex_none()
                        .text_size(theme::fs_12())
                        .text_color(theme::text_muted())
                        .child(key),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(theme::fs_13())
                        .text_color(theme::text())
                        .child(value),
                )
                .into_any_element(),
            UiElement::Progress { value, label, .. } => div()
                .flex()
                .flex_col()
                .gap(theme::s_4())
                .w_full()
                .when_some(label, |d, label| {
                    d.child(
                        div()
                            .text_size(theme::fs_12())
                            .text_color(theme::text_muted())
                            .child(label),
                    )
                })
                .child(
                    div()
                        .w_full()
                        .h(px(6.))
                        .rounded(theme::R_FULL)
                        .bg(theme::wash())
                        .child(
                            div()
                                .w(gpui::relative(value.clamp(0., 1.)))
                                .h_full()
                                .rounded(theme::R_FULL)
                                .bg(theme::signal()),
                        ),
                )
                .into_any_element(),
            UiElement::EmptyState {
                title, description, ..
            } => div()
                .flex()
                .flex_col()
                .items_center()
                .gap(theme::s_4())
                .py(theme::s_16())
                .w_full()
                .child(
                    svg()
                        .path(Icon::Info.path())
                        .size(theme::icon_lg())
                        .text_color(theme::text_subtle()),
                )
                .child(
                    div()
                        .text_size(theme::fs_13())
                        .font_weight(theme::FW_STRONG)
                        .text_color(theme::text_muted())
                        .child(title),
                )
                .when_some(description, |d, description| {
                    d.child(
                        div()
                            .text_size(theme::fs_12())
                            .text_color(theme::text_subtle())
                            .child(description),
                    )
                })
                .into_any_element(),
            UiElement::CodeBlock { code, language, .. } => div()
                .flex()
                .flex_col()
                .gap(theme::s_2())
                .w_full()
                .p(theme::s_8())
                .rounded(theme::r_8())
                .bg(theme::wash())
                .when_some(language, |d, language| {
                    d.child(
                        div()
                            .text_size(theme::fs_11())
                            .text_color(theme::text_subtle())
                            .child(language),
                    )
                })
                .child(
                    div()
                        .font_family("Consolas")
                        .text_size(theme::fs_12())
                        .text_color(theme::text())
                        .child(code),
                )
                .into_any_element(),
            UiElement::Button {
                id,
                label,
                style,
                disabled,
                ..
            } => {
                let selector = widget_selector(pid, panel_id, &id);
                let (pid_owned, panel_owned, wid) =
                    (pid.to_owned(), panel_id.to_owned(), id);
                let base = div()
                    .id(SharedString::from(selector.as_str()))
                    .debug_selector(move || selector)
                    .a11y_button(label.clone())
                    .flex_none()
                    .h(theme::h_ctl_sm())
                    .px(theme::s_12())
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(theme::r_8())
                    .border_1()
                    .text_size(theme::fs_13())
                    .child(label);
                let styled = match style {
                    ButtonStyle::Primary => base
                        .border_color(theme::signal())
                        .bg(theme::signal())
                        .text_color(theme::on_signal()),
                    ButtonStyle::Danger => base
                        .border_color(theme::danger())
                        .bg(theme::surface())
                        .text_color(theme::danger()),
                    ButtonStyle::Default => base
                        .border_color(theme::line())
                        .bg(theme::surface())
                        .text_color(theme::text()),
                };
                let styled = if disabled {
                    styled.opacity(0.5).cursor_not_allowed()
                } else {
                    styled.cursor_pointer().hover(|s| s.bg(theme::wash()))
                };
                styled
                    .when(!disabled, |d| {
                        d.on_click(cx.listener(move |this, _: &ClickEvent, _window, cx| {
                            this.send_plugin_event(
                                &pid_owned,
                                &panel_owned,
                                &wid,
                                UiEventKind::Click,
                                "",
                                cx,
                            );
                        }))
                    })
                    .into_any_element()
            }
            UiElement::TextInput {
                id,
                value,
                placeholder,
                ..
            } => {
                let selector = widget_selector(pid, panel_id, &id);
                let input = self.plugin_text_input(
                    entry,
                    &id,
                    &value,
                    placeholder.as_deref(),
                    window,
                    cx,
                );
                div()
                    .debug_selector(move || selector)
                    .flex_none()
                    .h(theme::h_ctl_sm())
                    .px(theme::s_8())
                    .flex()
                    .items_center()
                    .rounded(theme::r_8())
                    .border_1()
                    .border_color(theme::line())
                    .bg(theme::surface())
                    .text_size(theme::fs_13())
                    .child(input)
                    .into_any_element()
            }
            UiElement::Toggle { id, label, checked, .. } => {
                let selector = widget_selector(pid, panel_id, &id);
                let (pid_owned, panel_owned, wid) =
                    (pid.to_owned(), panel_id.to_owned(), id);
                let next = if checked { "false" } else { "true" };
                div()
                    .id(SharedString::from(selector.as_str()))
                    .debug_selector(move || selector)
                    .a11y_button(label.clone())
                    .aria_selected(checked)
                    .flex_none()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(theme::s_8())
                    .cursor_pointer()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(theme::fs_13())
                            .text_color(theme::text())
                            .child(label),
                    )
                    .child(
                        div()
                            .flex_none()
                            .w(theme::scaled_px(28.))
                            .h(theme::scaled_px(16.))
                            .rounded(theme::R_FULL)
                            .bg(if checked {
                                theme::signal()
                            } else {
                                theme::wash_strong()
                            })
                            .flex()
                            .items_center()
                            .when(checked, gpui::Styled::justify_end)
                            .when(!checked, gpui::Styled::justify_start)
                            .px(theme::s_2())
                            .child(
                                div()
                                    .size(theme::scaled_px(12.))
                                    .rounded(theme::R_FULL)
                                    .bg(if checked {
                                        theme::on_signal()
                                    } else {
                                        theme::text_muted()
                                    }),
                            ),
                    )
                    .on_click(cx.listener(move |this, _: &ClickEvent, _window, cx| {
                        this.send_plugin_event(
                            &pid_owned,
                            &panel_owned,
                            &wid,
                            UiEventKind::Toggle,
                            next,
                            cx,
                        );
                    }))
                    .into_any_element()
            }
            UiElement::Select {
                id,
                label,
                value,
                options,
                ..
            } => {
                let select_sel = widget_selector(pid, panel_id, &id);
                let (pid_owned, panel_owned, wid) =
                    (pid.to_owned(), panel_id.to_owned(), id);
                let mut column = div().flex().flex_col().gap(theme::s_4()).w_full();
                if let Some(label) = label {
                    column = column.child(
                        div()
                            .text_size(theme::fs_12())
                            .text_color(theme::text_muted())
                            .child(label),
                    );
                }
                let pid_for_row = pid_owned;
                let panel_for_row = panel_owned;
                let wid_for_row = wid;
                let chips = options.into_iter().map(move |option| {
                    let selected = option.value == value;
                    let (pid_opt, panel_opt, wid_opt) = (
                        pid_for_row.clone(),
                        panel_for_row.clone(),
                        wid_for_row.clone(),
                    );
                    let opt_selector = format!(
                        "plugin-widget:{pid_opt}:{panel_opt}:{wid_opt}:option:{}",
                        option.value
                    );
                    let payload = option.value.clone();
                    let opt_id = SharedString::from(opt_selector.as_str());
                    div()
                        .id(opt_id)
                        .debug_selector(move || opt_selector)
                        .a11y_button(option.label.clone())
                        .aria_selected(selected)
                        .flex_none()
                        .px(theme::s_8())
                        .py(theme::s_2())
                        .rounded(theme::r_8())
                        .border_1()
                        .border_color(if selected {
                            theme::signal()
                        } else {
                            theme::line()
                        })
                        .when(selected, |d| {
                            d.bg(theme::selection()).text_color(theme::text())
                        })
                        .when(!selected, |d| {
                            d.text_color(theme::text_muted())
                                .hover(|s| s.bg(theme::wash()))
                        })
                        .cursor_pointer()
                        .text_size(theme::fs_12())
                        .child(option.label)
                        .on_click(cx.listener(
                            move |this, _: &ClickEvent, _window, cx| {
                                this.send_plugin_event(
                                    &pid_opt,
                                    &panel_opt,
                                    &wid_opt,
                                    UiEventKind::Select,
                                    &payload,
                                    cx,
                                );
                            },
                        ))
                });
                column = column.child(
                    div()
                        .debug_selector(move || select_sel)
                        .flex()
                        .flex_wrap()
                        .gap(theme::s_4())
                        .children(chips),
                );
                column.into_any_element()
            }
            UiElement::List {
                id,
                items,
                selected,
                ..
            } => {
                let selector = widget_selector(pid, panel_id, &id);
                let scroll = self.plugin_scroll_handle(entry, &id, false);
                let count = items.len();
                if count == 0 {
                    div()
                        .debug_selector(move || selector)
                        .text_size(theme::fs_12())
                        .text_color(theme::text_subtle())
                        .child("—")
                        .into_any_element()
                } else {
                    let rows_h = theme::h_row() * count.min(12) as f32;
                    let list_id = SharedString::from(format!(
                        "plugin-list:{pid}:{panel_id}:{id}"
                    ));
                    let pid_for_rows = pid.to_owned();
                    let panel_for_rows = panel_id.to_owned();
                    let wid_for_rows = id.clone();
                    let items_for_rows = items;
                    let selected_for_rows = selected;
                    let list = uniform_list(
                        list_id,
                        count,
                        cx.processor(
                            move |_this: &mut Self,
                                  range: Range<usize>,
                                  _window: &mut Window,
                                  cx: &mut Context<Self>| {
                                Self::plugin_list_rows(
                                    range,
                                    &items_for_rows,
                                    selected_for_rows.as_deref(),
                                    &pid_for_rows,
                                    &panel_for_rows,
                                    &wid_for_rows,
                                    cx,
                                )
                            },
                        ),
                    )
                    .track_scroll(&scroll)
                    .w_full()
                    .h(rows_h);
                    div()
                        .debug_selector(move || selector)
                        .w_full()
                        .flex_none()
                        .overflow_hidden()
                        .rounded(theme::r_8())
                        .border_1()
                        .border_color(theme::line())
                        .bg(theme::surface())
                        .child(list)
                        .into_any_element()
                }
            }
            UiElement::Tree {
                id,
                items,
                selected,
                ..
            } => {
                let selector = widget_selector(pid, panel_id, &id);
                let scroll = self.plugin_scroll_handle(entry, &id, true);
                let count = items.len();
                if count == 0 {
                    div()
                        .debug_selector(move || selector)
                        .text_size(theme::fs_12())
                        .text_color(theme::text_subtle())
                        .child("—")
                        .into_any_element()
                } else {
                    let rows_h = theme::h_row() * count.min(12) as f32;
                    let tree_id = SharedString::from(format!(
                        "plugin-tree:{pid}:{panel_id}:{id}"
                    ));
                    let pid_for_rows = pid.to_owned();
                    let panel_for_rows = panel_id.to_owned();
                    let wid_for_rows = id.clone();
                    let items_for_rows: Vec<TreeItem> = items;
                    let selected_for_rows = selected;
                    let tree = uniform_list(
                        tree_id,
                        count,
                        cx.processor(
                            move |_this: &mut Self,
                                  range: Range<usize>,
                                  _window: &mut Window,
                                  cx: &mut Context<Self>| {
                                Self::plugin_tree_rows(
                                    range,
                                    &items_for_rows,
                                    selected_for_rows.as_deref(),
                                    &pid_for_rows,
                                    &panel_for_rows,
                                    &wid_for_rows,
                                    cx,
                                )
                            },
                        ),
                    )
                    .track_scroll(&scroll)
                    .w_full()
                    .h(rows_h);
                    div()
                        .debug_selector(move || selector)
                        .w_full()
                        .flex_none()
                        .overflow_hidden()
                        .rounded(theme::r_8())
                        .border_1()
                        .border_color(theme::line())
                        .bg(theme::surface())
                        .child(tree)
                        .into_any_element()
                }
            }
        };
        Some(element)
    }

    /// 取（或创建）控件对应的虚拟滚动手柄，重渲染时保留滚动位置。
    fn plugin_scroll_handle(
        &mut self,
        entry: &PanelEntry,
        widget_id: &str,
        tree: bool,
    ) -> UniformListScrollHandle {
        let key = (
            entry.plugin_id.clone(),
            entry.panel_id.clone(),
            widget_id.to_owned(),
        );
        let state = self
            .plugin_ui
            .widgets
            .entry(key)
            .or_insert_with(WidgetState::new);
        if tree {
            state.tree_scroll.clone()
        } else {
            state.list_scroll.clone()
        }
    }

    /// 取（或创建）文本输入框实体；插件返回的新树不覆盖正在编辑的输入框，保留光标。
    fn plugin_text_input(
        &mut self,
        entry: &PanelEntry,
        widget_id: &str,
        value: &str,
        placeholder: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TextInput> {
        let key = (
            entry.plugin_id.clone(),
            entry.panel_id.clone(),
            widget_id.to_owned(),
        );
        if let Some(input) = self
            .plugin_ui
            .widgets
            .get(&key)
            .and_then(|state| state.input.clone())
        {
            let focused = input.read(cx).focus_handle(cx).is_focused(window);
            let current = input.read(cx).text().to_owned();
            if !focused && current != value {
                input.update(cx, |input, cx| input.set_text(value.to_owned(), cx));
            }
            return input;
        }
        let placeholder_text = placeholder.unwrap_or_default().to_owned();
        let initial = value.to_owned();
        let input = cx.new(|cx| {
            let mut input = TextInput::new(placeholder_text, cx).key_stop();
            if !initial.is_empty() {
                input.set_text(initial, cx);
            }
            input
        });
        let (pid, panel, wid) = (
            entry.plugin_id.clone(),
            entry.panel_id.clone(),
            widget_id.to_owned(),
        );
        let subscription = cx.subscribe_in(
            &input,
            window,
            move |this: &mut Self,
                  _input: &Entity<TextInput>,
                  event: &InputEvent,
                  _window,
                  cx| {
                if matches!(event, InputEvent::Changed) {
                    this.plugin_input_changed(&pid, &panel, &wid, cx);
                }
            },
        );
        let state = self
            .plugin_ui
            .widgets
            .entry(key)
            .or_insert_with(WidgetState::new);
        state.input = Some(input.clone());
        state.input_sub = Some(subscription);
        input
    }

    /// 输入框内容变化：防抖 200 ms 后作为 `Input` 事件回传插件。
    fn plugin_input_changed(
        &mut self,
        plugin_id: &str,
        panel_id: &str,
        widget_id: &str,
        cx: &mut Context<Self>,
    ) {
        let key = (
            plugin_id.to_owned(),
            panel_id.to_owned(),
            widget_id.to_owned(),
        );
        let Some(state) = self.plugin_ui.widgets.get_mut(&key) else {
            return;
        };
        let Some(input) = state.input.clone() else {
            return;
        };
        let text = input.read(cx).text().to_owned();
        if text == state.input_sent {
            return;
        }
        state.input_pending = Some(text);
        let (pid, panel, wid) = (
            plugin_id.to_owned(),
            panel_id.to_owned(),
            widget_id.to_owned(),
        );
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(INPUT_DEBOUNCE).await;
            let _ = this.update(cx, |this, cx| {
                this.plugin_input_debounce_fired(&pid, &panel, &wid, cx);
            });
        });
        if let Some(state) = self.plugin_ui.widgets.get_mut(&key) {
            state.input_debounce = Some(task);
        }
    }

    /// 输入防抖到期：发送当前文本（与上次发送相同则跳过）。
    fn plugin_input_debounce_fired(
        &mut self,
        plugin_id: &str,
        panel_id: &str,
        widget_id: &str,
        cx: &mut Context<Self>,
    ) {
        let key = (
            plugin_id.to_owned(),
            panel_id.to_owned(),
            widget_id.to_owned(),
        );
        let Some(state) = self.plugin_ui.widgets.get_mut(&key) else {
            return;
        };
        let Some(pending) = state.input_pending.take() else {
            return;
        };
        if pending == state.input_sent {
            return;
        }
        state.input_sent.clone_from(&pending);
        self.send_plugin_event(
            plugin_id,
            panel_id,
            widget_id,
            UiEventKind::Input,
            &pending,
            cx,
        );
    }

    /// 测试辅助：读取当前面板的 UI 树。
    #[cfg(test)]
    pub(crate) fn plugin_panel_tree(&self) -> Option<&UiTree> {
        self.plugin_ui
            .session
            .as_ref()
            .and_then(|s| s.tree.as_ref())
    }

    /// 测试辅助：读取面板错误状态。
    #[cfg(test)]
    pub(crate) fn plugin_panel_error(&self) -> Option<&str> {
        self.plugin_ui
            .session
            .as_ref()
            .and_then(|s| s.error.as_deref())
    }

    /// 测试辅助：面板是否展开。
    #[cfg(test)]
    pub(crate) const fn plugin_panel_is_open(&self) -> bool {
        self.plugin_ui.open
    }

    /// 测试辅助：实际发起 `render-panel` 的次数。
    #[cfg(test)]
    pub(crate) const fn plugin_panel_render_calls(&self) -> u64 {
        self.plugin_ui.render_calls
    }

    /// 测试辅助：读取控件文本输入框当前内容。
    #[cfg(test)]
    pub(crate) fn plugin_panel_input_text(&self, widget_id: &str, cx: &App) -> Option<String> {
        let key = self
            .plugin_ui
            .active_key
            .as_ref()?
            .split_once(':')
            .map(|(p, panel)| (p.to_owned(), panel.to_owned()))?;
        let state = self
            .plugin_ui
            .widgets
            .get(&(key.0, key.1, widget_id.to_owned()))?;
        state.input.as_ref().map(|input| input.read(cx).text().to_owned())
    }

    /// 测试辅助：向文本输入框写入文本（触发 Changed 与防抖事件）。
    #[cfg(test)]
    pub(crate) fn plugin_panel_set_input_for_test(
        &mut self,
        widget_id: &str,
        text: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self
            .plugin_ui
            .active_key
            .as_ref()
            .and_then(|k| k.split_once(':'))
            .map(|(p, panel)| (p.to_owned(), panel.to_owned()))
        else {
            return;
        };
        let widget_key = (key.0.clone(), key.1.clone(), widget_id.to_owned());
        if let Some(input) = self
            .plugin_ui
            .widgets
            .get(&widget_key)
            .and_then(|s| s.input.clone())
        {
            input.update(cx, |input, cx| input.set_text(text.to_owned(), cx));
            // 模拟用户输入：真实键盘输入会发出 `Changed`，这里直接走同一个处理入口。
            self.plugin_input_changed(&key.0, &key.1, widget_id, cx);
        }
    }

    /// 测试辅助：把焦点移到某个文本输入框（模拟用户点击输入框后再输入）。
    #[cfg(test)]
    pub(crate) fn plugin_panel_focus_input_for_test(
        &mut self,
        widget_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self
            .plugin_ui
            .active_key
            .as_ref()
            .and_then(|k| k.split_once(':'))
            .map(|(p, panel)| (p.to_owned(), panel.to_owned()))
        else {
            return;
        };
        let widget_key = (key.0, key.1, widget_id.to_owned());
        if let Some(input) = self
            .plugin_ui
            .widgets
            .get(&widget_key)
            .and_then(|s| s.input.clone())
        {
            let focus = input.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
        }
    }

    /// 测试辅助：把最近渲染时间置为当前时刻，便于确定性验证 100 ms 节流。
    #[cfg(test)]
    pub(crate) fn plugin_panel_mark_rendered_now_for_test(&mut self) {
        self.plugin_ui.last_render_at = Some(Instant::now());
    }

    /// 测试辅助：按与实际拖动相同的路径保存面板宽度。
    #[cfg(test)]
    pub(crate) fn plugin_panel_set_width_for_test(&mut self, width: f32, cx: &mut Context<Self>) {
        self.plugin_ui.live_width = Some(width);
        self.plugin_ui.resizing = true;
        self.finish_plugin_panel_drag(cx);
    }
}

/// 判断 Spacer 节点是否缺省尺寸（弹性占位）。
fn size_is_none(tree: &UiTree, ix: usize) -> bool {
    matches!(
        tree.nodes.get(ix),
        Some(UiElement::Spacer { size: None, .. })
    )
}

impl Workspace {
    /// 渲染虚拟滚动列表的可见行（`uniform_list` 回调）。
    #[allow(
        clippy::too_many_arguments,
        reason = "row rendering needs the widget key and data slices; splitting the struct only adds noise"
    )]
    fn plugin_list_rows(
        range: Range<usize>,
        items: &[ListItem],
        selected: Option<&str>,
        plugin_id: &str,
        panel_id: &str,
        widget_id: &str,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut rows = Vec::with_capacity(range.len());
        for index in range {
            let Some(item) = items.get(index) else {
                continue;
            };
            let is_selected =
                item.selected || selected == Some(item.id.as_str());
            let selector = format!(
                "plugin-widget:{plugin_id}:{panel_id}:{widget_id}:item:{}",
                item.id
            );
            let (pid, panel, wid, payload) = (
                plugin_id.to_owned(),
                panel_id.to_owned(),
                widget_id.to_owned(),
                item.id.clone(),
            );
            let title = item.title.clone();
            let subtitle = item.subtitle.clone();
            let row_id = SharedString::from(selector.as_str());
            let row = div()
                .id(row_id)
                .debug_selector(move || selector)
                .h(theme::h_row())
                .px(theme::s_8())
                .flex()
                .items_center()
                .gap(theme::s_8())
                .w_full()
                .cursor_pointer()
                .when(is_selected, |d| d.bg(theme::selection()))
                .when(!is_selected, |d| d.hover(|s| s.bg(theme::wash())))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(theme::fs_13())
                        .text_color(theme::text())
                        .child(title),
                )
                .when_some(subtitle, |d, subtitle| {
                    d.child(
                        div()
                            .flex_none()
                            .text_size(theme::fs_11())
                            .text_color(theme::text_subtle())
                            .child(subtitle),
                    )
                })
                .on_click(cx.listener(move |this, _: &ClickEvent, _window, cx| {
                    this.send_plugin_event(
                        &pid,
                        &panel,
                        &wid,
                        UiEventKind::ListSelect,
                        &payload,
                        cx,
                    );
                }));
            rows.push(row.into_any_element());
        }
        rows
    }

    /// 渲染虚拟滚动树的可见行（`uniform_list` 回调）。
    #[allow(
        clippy::too_many_arguments,
        reason = "row rendering needs the widget key and data slices; splitting the struct only adds noise"
    )]
    fn plugin_tree_rows(
        range: Range<usize>,
        items: &[TreeItem],
        selected: Option<&str>,
        plugin_id: &str,
        panel_id: &str,
        widget_id: &str,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut rows = Vec::with_capacity(range.len());
        for index in range {
            let Some(item) = items.get(index) else {
                continue;
            };
            let is_selected =
                item.selected || selected == Some(item.id.as_str());
            let selector = format!(
                "plugin-widget:{plugin_id}:{panel_id}:{widget_id}:node:{}",
                item.id
            );
            let (pid, panel, wid, payload) = (
                plugin_id.to_owned(),
                panel_id.to_owned(),
                widget_id.to_owned(),
                item.id.clone(),
            );
            let label = item.label.clone();
            let indent = theme::s_8() + theme::s_12() * f32::from(item.depth);
            let has_children = item.has_children;
            let row_id = SharedString::from(selector.as_str());
            let row = div()
                .id(row_id)
                .debug_selector(move || selector)
                .h(theme::h_row())
                .pl(indent)
                .pr(theme::s_8())
                .flex()
                .items_center()
                .gap(theme::s_4())
                .w_full()
                .cursor_pointer()
                .when(is_selected, |d| d.bg(theme::selection()))
                .when(!is_selected, |d| d.hover(|s| s.bg(theme::wash())))
                .child(
                    div()
                        .flex_none()
                        .size(theme::icon_sm())
                        .flex()
                        .items_center()
                        .justify_center()
                        .when(has_children, |d| {
                            d.child(
                                svg()
                                    .path(Icon::ChevronRight.path())
                                    .size(theme::icon_sm())
                                    .text_color(theme::text_subtle()),
                            )
                        }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(theme::fs_13())
                        .text_color(theme::text())
                        .child(label),
                )
                .on_click(cx.listener(move |this, _: &ClickEvent, _window, cx| {
                    this.send_plugin_event(
                        &pid,
                        &panel,
                        &wid,
                        UiEventKind::TreeSelect,
                        &payload,
                        cx,
                    );
                }));
            rows.push(row.into_any_element());
        }
        rows
    }
}
