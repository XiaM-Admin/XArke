//! Arke 插件开发 SDK（面向 `wasm32-wasip2` guest，不依赖 `wasmtime` 宿主）。
//!
//! 本 crate 封装 `wit-bindgen` 生成的 `arke:plugin@1.0.0` 绑定，提供：
//!
//! * [`export_plugin!`]：一行导出插件组件（实现 [`Guest`] 与所需扩展接口后调用）；
//! * [`PreviewBuilder`]：构造 `preview-output` 文本 / SVG / PNG 输出；
//! * [`UiTreeBuilder`]：构造宿主声明式侧边面板 UI 树与宿主意图 JSON；
//! * [`FormBuilder`]：构造与读取动作表单键值对；
//! * 错误辅助函数（[`invalid_argument`] 等）。
//!
//! 内嵌 `wit/v1` 契约副本（测试断言与宿主 `crates/plugins/wit/v1` 字节一致，防契约漂移）。

// 测试失败应立即停下：允许测试代码 unwrap / expect / panic。
#![cfg_attr(
    test,
    allow(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::unwrap_in_result,
        clippy::panic,
        reason = "a failing test should stop right there"
    )
)]

// 由 WIT 契约生成的 guest 绑定；生成代码不满足本 workspace 的文档与 lint 约束，整体放宽。
#[allow(
    clippy::all,
    clippy::pedantic,
    missing_docs,
    unreachable_pub,
    unused_lifetimes,
    trivial_numeric_casts,
    reason = "wit-bindgen 生成的绑定代码无法按项目规范手工改写"
)]
pub mod bindings {
    wit_bindgen::generate!({
        path: "wit/v1",
        world: "full",
        generate_all,
        pub_export_macro: true,
        export_macro_name: "export_full",
    });
}

pub use bindings::Guest;
pub use bindings::InitResult;
pub use bindings::arke::plugin::host;
pub use bindings::arke::plugin::types::{FileRef, LogLevel, PluginError};
pub use serde_json;
pub use bindings::exports::arke::plugin::{
    actions, columns, hooks, preview, search, ui,
};

/// 生成 `<plugin>` 组件导出（实现 `init` 与全部扩展接口后调用一次）。
///
/// ```ignore
/// arke_plugin_sdk::export_plugin!(MyPlugin);
/// ```
#[macro_export]
macro_rules! export_plugin {
    ($plugin:ident) => {
        $crate::bindings::export_full!($plugin with_types_in $crate::bindings);
    };
}

/// 插件 guest 函数的统一错误类型（WIT 返回 `result<_, string>`）。
pub type PluginResult<T> = Result<T, String>;

/// 构造“参数非法”错误消息。
#[must_use]
pub fn invalid_argument(detail: impl AsRef<str>) -> String {
    format!("invalid argument: {}", detail.as_ref())
}

/// 构造“权限不足”错误消息。
#[must_use]
pub fn permission_denied(detail: impl AsRef<str>) -> String {
    format!("permission denied: {}", detail.as_ref())
}

/// 构造“未找到”错误消息。
#[must_use]
pub fn not_found(detail: impl AsRef<str>) -> String {
    format!("not found: {}", detail.as_ref())
}

/// 构造“不支持”错误消息。
#[must_use]
pub fn unsupported(detail: impl AsRef<str>) -> String {
    format!("unsupported: {}", detail.as_ref())
}

/// 构造“内部 IO 失败”错误消息。
#[must_use]
pub fn io_error(detail: impl AsRef<str>) -> String {
    format!("io error: {}", detail.as_ref())
}

/// 预览输出构建器：按 `kind` 选择宿主渲染器并填充可选内容。
///
/// ```
/// use arke_plugin_sdk::PreviewBuilder;
/// let out = PreviewBuilder::text("notes.txt", "Hello").build();
/// assert_eq!(out.kind, "text");
/// assert_eq!(out.title, "notes.txt");
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PreviewBuilder {
    kind: String,
    title: String,
    text: Option<String>,
    svg: Option<String>,
    png: Option<Vec<u8>>,
}

impl PreviewBuilder {
    /// 新建指定 `kind`（如 `"text"` / `"markdown"` / `"svg"` / `"png"`）的预览构建器。
    #[must_use]
    pub fn new(kind: impl Into<String>) -> Self {
        Self {
            kind: kind.into(),
            ..Self::default()
        }
    }

    /// 纯文本预览。
    #[must_use]
    pub fn text(title: impl Into<String>, body: impl Into<String>) -> Self {
        Self::new("text")
            .with_title(title)
            .with_text(body)
    }

    /// Markdown 预览。
    #[must_use]
    pub fn markdown(title: impl Into<String>, body: impl Into<String>) -> Self {
        Self::new("markdown")
            .with_title(title)
            .with_text(body)
    }

    /// SVG 预览（宿主按安全管线栅格化）。
    #[must_use]
    pub fn svg(title: impl Into<String>, svg: impl Into<String>) -> Self {
        Self::new("svg").with_title(title).with_svg(svg)
    }

    /// PNG 位图预览。
    #[must_use]
    pub fn png(title: impl Into<String>, png: impl Into<Vec<u8>>) -> Self {
        Self::new("png").with_title(title).with_png(png)
    }

    /// 设置标题。
    #[must_use]
    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.title = title.into();
        self
    }

    /// 设置文本 / Markdown 正文。
    #[must_use]
    pub fn with_text(mut self, body: impl Into<String>) -> Self {
        self.text = Some(body.into());
        self
    }

    /// 设置 SVG 文本。
    #[must_use]
    pub fn with_svg(mut self, svg: impl Into<String>) -> Self {
        self.svg = Some(svg.into());
        self
    }

    /// 设置 PNG 字节。
    #[must_use]
    pub fn with_png(mut self, png: impl Into<Vec<u8>>) -> Self {
        self.png = Some(png.into());
        self
    }

    /// 生成 WIT `preview-output` 记录。
    #[must_use]
    pub fn build(self) -> preview::PreviewOutput {
        preview::PreviewOutput {
            kind: self.kind,
            title: self.title,
            text: self.text,
            svg: self.svg,
            png: self.png,
        }
    }

    /// 以成功结果返回（便于在 `render_preview` 中直接 `?`）。
    pub fn into_result(self) -> PluginResult<preview::PreviewOutput> {
        Ok(self.build())
    }
}

/// 动作表单键值构建器（对应 WIT `form-values: list<tuple<string, string>>`）。
///
/// ```
/// use arke_plugin_sdk::FormBuilder;
/// let values = FormBuilder::new()
///     .select("tier", "balanced")
///     .flag("keep_backup", true)
///     .number("quality", 85)
///     .build();
/// assert_eq!(values.len(), 3);
/// assert_eq!(arke_plugin_sdk::form_value(&values, "quality"), Some("85"));
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FormBuilder {
    values: Vec<(String, String)>,
}

impl FormBuilder {
    /// 新建空表单值集合。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 追加任意键值（同名键后写覆盖先写）。
    #[must_use]
    pub fn raw(mut self, id: &str, value: impl Into<String>) -> Self {
        let value = value.into();
        if let Some(slot) = self.values.iter_mut().find(|(key, _)| key == id) {
            slot.1 = value;
        } else {
            self.values.push((id.to_owned(), value));
        }
        self
    }

    /// 文本 / 单选 / 下拉值。
    #[must_use]
    pub fn text(self, id: &str, value: &str) -> Self {
        self.raw(id, value)
    }

    /// 下拉 / 单选值（与 [`Self::text`] 同义，语义更清晰）。
    #[must_use]
    pub fn select(self, id: &str, value: &str) -> Self {
        self.raw(id, value)
    }

    /// 复选框值（`"true"` / `"false"`）。
    #[must_use]
    pub fn flag(self, id: &str, value: bool) -> Self {
        self.raw(id, if value { "true" } else { "false" })
    }

    /// 数值 / 范围值。
    #[must_use]
    pub fn number(self, id: &str, value: i64) -> Self {
        self.raw(id, value.to_string())
    }

    /// 产出 WIT 调用参数。
    #[must_use]
    pub fn build(self) -> Vec<(String, String)> {
        self.values
    }
}

/// 读取表单键值（缺失返回 `None`）。
#[must_use]
pub fn form_value<'a>(values: &'a [(String, String)], id: &str) -> Option<&'a str> {
    values
        .iter()
        .rev()
        .find(|(key, _)| key == id)
        .map(|(_, value)| value.as_str())
}

/// 读取复选框值（未提供或无法识别时用 `default`）。
#[must_use]
pub fn form_flag(values: &[(String, String)], id: &str, default: bool) -> bool {
    match form_value(values, id).map(str::trim) {
        Some("true" | "1" | "yes" | "on") => true,
        Some("false" | "0" | "no" | "off") => false,
        _ => default,
    }
}

/// 读取数值（未提供或无法解析时用 `default`）。
#[must_use]
pub fn form_i64(values: &[(String, String)], id: &str, default: i64) -> i64 {
    form_value(values, id)
        .and_then(|raw| raw.trim().parse().ok())
        .unwrap_or(default)
}

/// 宿主发回面板控件的交互事件（与宿主 `ui::UiEvent` JSON 同构）。
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
pub struct UiEvent {
    /// 触发事件的控件 ID。
    pub widget_id: String,
    /// 事件类型（`click` / `input` / `toggle` / `select` / `list_select` / `tree_select`）。
    pub kind: String,
    /// 事件负载（输入文本、选中值或条目 ID）。
    #[serde(default)]
    pub payload: String,
}

/// 解析宿主发来的面板事件 JSON。
pub fn parse_ui_event(json: &str) -> PluginResult<UiEvent> {
    serde_json::from_str(json).map_err(|err| invalid_argument(format!("ui event JSON: {err}")))
}

/// 插件请求宿主执行的受控意图（序列化格式与宿主 `ui::UiIntent` 一致）。
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum UiIntent {
    /// 让当前标签页跳转到指定目录。
    NavigateTo {
        /// 目标目录路径。
        path: String,
    },
    /// 在当前目录中选中指定文件。
    SelectFiles {
        /// 文件 / 目录路径列表。
        paths: Vec<String>,
    },
    /// 弹出提示信息。
    Notify {
        /// 提示文案。
        message: String,
    },
    /// 复制文本到剪贴板。
    CopyText {
        /// 待复制文本。
        text: String,
    },
}

impl UiIntent {
    /// `NavigateTo` 意图。
    #[must_use]
    pub fn navigate_to(path: impl Into<String>) -> Self {
        Self::NavigateTo { path: path.into() }
    }

    /// `SelectFiles` 意图。
    #[must_use]
    pub fn select_files(paths: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::SelectFiles {
            paths: paths.into_iter().map(Into::into).collect(),
        }
    }

    /// `Notify` 意图。
    #[must_use]
    pub fn notify(message: impl Into<String>) -> Self {
        Self::Notify {
            message: message.into(),
        }
    }

    /// `CopyText` 意图。
    #[must_use]
    pub fn copy_text(text: impl Into<String>) -> Self {
        Self::CopyText { text: text.into() }
    }
}

/// 声明式 UI 树构建器：节点表 + 根索引，输出宿主接受的 JSON。
///
/// 每个创建方法返回节点引用 [`NodeId`]，容器方法接收子节点；被容器引用的节点自动从根列表
/// 移除，未被子节点引用的顶层节点保留为根。输出结构：
/// `{"version":1,"roots":[...],"nodes":[{"type":"text","text":"..."}, ...]}`。
///
/// ```
/// use arke_plugin_sdk::{UiIntent, UiTreeBuilder};
/// let mut ui = UiTreeBuilder::new();
/// let title = ui.text("Status");
/// let button = ui.button("refresh", "Refresh");
/// let root = ui.column(&[title, button]);
/// ui.keep_only(&[root]);
/// let response = ui.response_json(&[UiIntent::notify("done")]);
/// assert!(response.contains("\"intents\""));
/// ```
#[derive(Clone, Debug, Default)]
pub struct UiTreeBuilder {
    nodes: Vec<serde_json::Value>,
    roots: Vec<usize>,
}

/// 节点引用（指向 [`UiTreeBuilder`] 内的节点表下标）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NodeId(pub usize);

impl UiTreeBuilder {
    /// 新建空树构建器。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 追加节点并默认登记为根，返回其引用。
    fn add(&mut self, node: serde_json::Value) -> NodeId {
        let ix = self.nodes.len();
        self.nodes.push(node);
        self.roots.push(ix);
        NodeId(ix)
    }

    /// 把子节点从根列表中移除（被容器收养）。
    fn adopt(&mut self, children: &[NodeId]) {
        self.roots
            .retain(|root| !children.iter().any(|child| child.0 == *root));
    }

    fn children_json(children: &[NodeId]) -> Vec<usize> {
        children.iter().map(|child| child.0).collect()
    }

    /// 清空根列表并只保留给定节点作为根。
    pub fn keep_only(&mut self, roots: &[NodeId]) {
        self.roots = roots.iter().map(|node| node.0).collect();
    }

    /// 纵向布局容器。
    pub fn column(&mut self, children: &[NodeId]) -> NodeId {
        self.adopt(children);
        self.add(serde_json::json!({
            "type": "column",
            "children": Self::children_json(children),
        }))
    }

    /// 横向布局容器。
    pub fn row(&mut self, children: &[NodeId]) -> NodeId {
        self.adopt(children);
        self.add(serde_json::json!({
            "type": "row",
            "children": Self::children_json(children),
        }))
    }

    /// 带标题的分组区块。
    pub fn section(&mut self, title: &str, children: &[NodeId]) -> NodeId {
        self.adopt(children);
        self.add(serde_json::json!({
            "type": "section",
            "title": title,
            "children": Self::children_json(children),
        }))
    }

    /// 水平分隔线。
    pub fn divider(&mut self) -> NodeId {
        self.add(serde_json::json!({ "type": "divider" }))
    }

    /// 占位空白（固定高度或缺省弹性）。
    pub fn spacer(&mut self, size: Option<u16>) -> NodeId {
        let mut node = serde_json::json!({ "type": "spacer" });
        if let Some(size) = size {
            node["size"] = serde_json::json!(size);
        }
        self.add(node)
    }

    /// 正文文本。
    pub fn text(&mut self, text: &str) -> NodeId {
        self.add(serde_json::json!({ "type": "text", "text": text }))
    }

    /// 带字号 / 色调语义的文本（`size`: `small`/`body`/`subtitle`/`title`；
    /// `tone`: `default`/`muted`/`subtle`/`signal`/`success`/`warning`/`danger`）。
    pub fn styled_text(&mut self, text: &str, size: &str, tone: &str) -> NodeId {
        self.add(serde_json::json!({
            "type": "text",
            "text": text,
            "size": size,
            "tone": tone,
        }))
    }

    /// 受限图标（白名单图标名如 `bolt` / `folder` / `search`）。
    pub fn icon(&mut self, name: &str, tone: &str) -> NodeId {
        self.add(serde_json::json!({
            "type": "icon",
            "name": name,
            "tone": tone,
        }))
    }

    /// 状态徽章。
    pub fn badge(&mut self, text: &str, tone: &str) -> NodeId {
        self.add(serde_json::json!({
            "type": "badge",
            "text": text,
            "tone": tone,
        }))
    }

    /// 键值对行。
    pub fn key_value(&mut self, key: &str, value: &str) -> NodeId {
        self.add(serde_json::json!({
            "type": "key_value",
            "key": key,
            "value": value,
        }))
    }

    /// 进度条（`value` 在 0.0..=1.0）。
    pub fn progress(&mut self, value: f32, label: Option<&str>) -> NodeId {
        let mut node = serde_json::json!({ "type": "progress", "value": value });
        if let Some(label) = label {
            node["label"] = serde_json::json!(label);
        }
        self.add(node)
    }

    /// 空状态占位。
    pub fn empty_state(&mut self, title: &str, description: Option<&str>) -> NodeId {
        let mut node = serde_json::json!({ "type": "empty_state", "title": title });
        if let Some(description) = description {
            node["description"] = serde_json::json!(description);
        }
        self.add(node)
    }

    /// 代码块。
    pub fn code_block(&mut self, code: &str, language: Option<&str>) -> NodeId {
        let mut node = serde_json::json!({ "type": "code_block", "code": code });
        if let Some(language) = language {
            node["language"] = serde_json::json!(language);
        }
        self.add(node)
    }

    /// 按钮（`style`: `default`/`primary`/`danger`）。
    pub fn button(&mut self, id: &str, label: &str) -> NodeId {
        self.button_styled(id, label, "default", false)
    }

    /// 带样式 / 禁用状态的按钮。
    pub fn button_styled(&mut self, id: &str, label: &str, style: &str, disabled: bool) -> NodeId {
        self.add(serde_json::json!({
            "type": "button",
            "id": id,
            "label": label,
            "style": style,
            "disabled": disabled,
        }))
    }

    /// 单行文本输入框。
    pub fn text_input(&mut self, id: &str, value: &str, placeholder: Option<&str>) -> NodeId {
        let mut node = serde_json::json!({ "type": "text_input", "id": id, "value": value });
        if let Some(placeholder) = placeholder {
            node["placeholder"] = serde_json::json!(placeholder);
        }
        self.add(node)
    }

    /// 开关。
    pub fn toggle(&mut self, id: &str, label: &str, checked: bool) -> NodeId {
        self.add(serde_json::json!({
            "type": "toggle",
            "id": id,
            "label": label,
            "checked": checked,
        }))
    }

    /// 下拉选择（`options`: `(value, label)` 列表）。
    pub fn select(
        &mut self,
        id: &str,
        label: Option<&str>,
        value: &str,
        options: &[(&str, &str)],
    ) -> NodeId {
        let options: Vec<serde_json::Value> = options
            .iter()
            .map(|(value, label)| serde_json::json!({ "value": value, "label": label }))
            .collect();
        let mut node = serde_json::json!({
            "type": "select",
            "id": id,
            "value": value,
            "options": options,
        });
        if let Some(label) = label {
            node["label"] = serde_json::json!(label);
        }
        self.add(node)
    }

    /// 列表条目构建参数：`(id, title, subtitle, selected)`。
    #[allow(
        clippy::type_complexity,
        reason = "simple tuple row for builder ergonomics"
    )]
    pub fn list(
        &mut self,
        id: &str,
        items: &[(&str, &str, Option<&str>, bool)],
        selected: Option<&str>,
    ) -> NodeId {
        let items: Vec<serde_json::Value> = items
            .iter()
            .map(|(item_id, title, subtitle, selected)| {
                let mut item = serde_json::json!({
                    "id": item_id,
                    "title": title,
                    "selected": selected,
                });
                if let Some(subtitle) = subtitle {
                    item["subtitle"] = serde_json::json!(subtitle);
                }
                item
            })
            .collect();
        let mut node = serde_json::json!({ "type": "list", "id": id, "items": items });
        if let Some(selected) = selected {
            node["selected"] = serde_json::json!(selected);
        }
        self.add(node)
    }

    /// 树条目构建参数：`(id, label, depth, has_children, expanded, selected)`。
    #[allow(
        clippy::type_complexity,
        reason = "simple tuple row for builder ergonomics"
    )]
    pub fn tree(
        &mut self,
        id: &str,
        items: &[(&str, &str, u8, bool, Option<bool>, bool)],
        selected: Option<&str>,
    ) -> NodeId {
        let items: Vec<serde_json::Value> = items
            .iter()
            .map(|(item_id, label, depth, has_children, expanded, selected)| {
                let mut item = serde_json::json!({
                    "id": item_id,
                    "label": label,
                    "depth": depth,
                    "has_children": has_children,
                    "selected": selected,
                });
                if let Some(expanded) = expanded {
                    item["expanded"] = serde_json::json!(expanded);
                }
                item
            })
            .collect();
        let mut node = serde_json::json!({ "type": "tree", "id": id, "items": items });
        if let Some(selected) = selected {
            node["selected"] = serde_json::json!(selected);
        }
        self.add(node)
    }

    /// 纯 UI 树 JSON（`render-panel` 的常见返回值）。
    #[must_use]
    pub fn tree_json(&self) -> String {
        serde_json::json!({
            "version": 1,
            "roots": self.roots,
            "nodes": self.nodes,
        })
        .to_string()
    }

    /// 带宿主意图的响应 JSON（`handle-event` 的返回值）。
    #[must_use]
    pub fn response_json(&self, intents: &[UiIntent]) -> String {
        serde_json::json!({
            "tree": {
                "version": 1,
                "roots": self.roots,
                "nodes": self.nodes,
            },
            "intents": intents,
        })
        .to_string()
    }

    /// 仅宿主意图的响应 JSON（不更新 UI 树）。
    #[must_use]
    pub fn intents_only_json(intents: &[UiIntent]) -> String {
        serde_json::json!({ "intents": intents }).to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_builder_builds_text_and_svg_outputs() {
        let out = PreviewBuilder::text("notes.txt", "Hello").build();
        assert_eq!(out.kind, "text");
        assert_eq!(out.title, "notes.txt");
        assert_eq!(out.text.as_deref(), Some("Hello"));
        assert!(out.svg.is_none() && out.png.is_none());

        let svg = PreviewBuilder::svg("art.svg", "<svg/>")
            .with_text("alt")
            .build();
        assert_eq!(svg.kind, "svg");
        assert_eq!(svg.svg.as_deref(), Some("<svg/>"));
        let png = PreviewBuilder::png("a.png", vec![1u8, 2, 3]).build();
        assert_eq!(png.png.as_deref(), Some(&[1u8, 2, 3][..]));
        assert!(PreviewBuilder::markdown("m.md", "# hi").into_result().is_ok());
    }

    #[test]
    fn form_builder_builds_and_reads_values() {
        let values = FormBuilder::new()
            .select("tier", "balanced")
            .flag("keep_backup", true)
            .flag("png_to_jpeg", false)
            .number("quality", 85)
            .text("tier", "extreme")
            .build();
        assert_eq!(values.len(), 4);
        assert_eq!(form_value(&values, "tier"), Some("extreme"));
        assert_eq!(form_value(&values, "quality"), Some("85"));
        assert_eq!(form_value(&values, "missing"), None);
        assert!(form_flag(&values, "keep_backup", false));
        assert!(!form_flag(&values, "png_to_jpeg", true));
        assert!(form_flag(&values, "missing", true));
        assert_eq!(form_i64(&values, "quality", 0), 85);
        assert_eq!(form_i64(&values, "missing", 42), 42);
    }

    #[test]
    fn ui_tree_builder_emits_host_compatible_json() {
        let mut ui = UiTreeBuilder::new();
        let title = ui.styled_text("Board", "subtitle", "default");
        let badge = ui.badge("ready", "success");
        let q = ui.text_input("q", "", Some("Search"));
        let tog = ui.toggle("flag", "Enabled", true);
        let btn = ui.button("run", "Run");
        let pick = ui.select(
            "mode",
            Some("Mode"),
            "b",
            &[("a", "Alpha"), ("b", "Beta")],
        );
        let list = ui.list(
            "items",
            &[("i1", "One", Some("first"), true)],
            Some("i1"),
        );
        let tree = ui.tree(
            "tree",
            &[("n1", "Root", 0, true, Some(true), false)],
            None,
        );
        let kv = ui.key_value("Files", "3");
        let bar = ui.progress(0.5, Some("Half"));
        let code = ui.code_block("fn main() {}", Some("rust"));
        let empty = ui.empty_state("Nothing", Some("Pick a folder"));
        let div = ui.divider();
        let space = ui.spacer(Some(8));
        let icon = ui.icon("folder", "muted");
        let header = ui.row(&[title, badge]);
        let root = ui.column(&[
            header, q, tog, btn, pick, list, tree, kv, bar, code, empty, div, space, icon,
        ]);
        ui.keep_only(&[root]);
        let tree_json = ui.tree_json();
        let value: serde_json::Value = serde_json::from_str(&tree_json).unwrap();
        assert_eq!(value["version"], 1);
        assert_eq!(value["roots"], serde_json::json!([value["nodes"].as_array().unwrap().len() - 1]));
        assert_eq!(value["nodes"][0]["type"], "text");
        assert_eq!(value["nodes"][1]["type"], "badge");
        let root_node = value["nodes"][value["roots"][0].as_u64().unwrap() as usize].clone();
        assert_eq!(root_node["type"], "column");
        assert_eq!(root_node["children"].as_array().unwrap().len(), 14);

        let response = ui.response_json(&[
            UiIntent::navigate_to(r"C:\temp"),
            UiIntent::select_files([r"C:\a.txt", r"C:\b.txt"]),
            UiIntent::notify("done"),
            UiIntent::copy_text("token"),
        ]);
        let response: serde_json::Value = serde_json::from_str(&response).unwrap();
        assert_eq!(response["tree"]["version"], 1);
        assert_eq!(response["intents"][0]["type"], "navigate_to");
        assert_eq!(response["intents"][0]["path"], r"C:\temp");
        assert_eq!(response["intents"][1]["type"], "select_files");
        assert_eq!(response["intents"][2]["message"], "done");
        assert_eq!(response["intents"][3]["text"], "token");
        let intents = UiTreeBuilder::intents_only_json(&[UiIntent::notify("hi")]);
        let intents: serde_json::Value = serde_json::from_str(&intents).unwrap();
        assert!(intents.get("tree").is_none());
        assert_eq!(intents["intents"][0]["type"], "notify");
    }

    #[test]
    fn parse_ui_event_reads_widget_events() {
        let event = parse_ui_event(
            r#"{"widget_id":"refresh","kind":"click","payload":""}"#,
        )
        .unwrap();
        assert_eq!(event.widget_id, "refresh");
        assert_eq!(event.kind, "click");
        assert!(event.payload.is_empty());
        assert!(parse_ui_event("not json").is_err());
    }

    /// 内嵌 `wit/v1` 副本必须与宿主 `crates/plugins/wit/v1` 字节一致，防契约漂移。
    #[test]
    fn embedded_wit_matches_host_contract_byte_for_byte() {
        let sdk_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("wit/v1");
        let host_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("plugins")
            .join("wit")
            .join("v1");
        let mut sdk_files: Vec<String> = std::fs::read_dir(&sdk_dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        let mut host_files: Vec<String> = std::fs::read_dir(&host_dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        sdk_files.sort();
        host_files.sort();
        assert_eq!(sdk_files, host_files, "WIT file list drifted");
        for name in &sdk_files {
            let sdk = std::fs::read(sdk_dir.join(name)).unwrap();
            let host = std::fs::read(host_dir.join(name)).unwrap();
            assert_eq!(sdk, host, "WIT contract drifted in {name}");
        }
    }

    #[test]
    fn error_helpers_prefix_messages() {
        assert_eq!(invalid_argument("bad"), "invalid argument: bad");
        assert_eq!(permission_denied("no"), "permission denied: no");
        assert_eq!(not_found("x"), "not found: x");
        assert_eq!(unsupported("u"), "unsupported: u");
        assert_eq!(io_error("e"), "io error: e");
    }
}
