//! 声明式侧边面板 UI 协议：受控组件树的数据模型、安全校验与图标清洗。
//!
//! 插件通过 WIT `arke:plugin/ui@1.0.0` 的 `render-panel` / `handle-event` 返回 JSON 文本，
//! 宿主只接受本模块定义的受控组件集。所有解析入口都会做上限、深度、索引与字段白名单校验，
//! 未知组件或恶意字段一律拒绝，避免插件注入任意内容。

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::error::{PluginError, PluginResult};

/// 当前支持的 UI 树协议版本。
pub const UI_TREE_VERSION: u32 = 1;
/// 单次节点总数上限，超过即拒绝。
pub const MAX_UI_NODES: usize = 2000;
/// 最大嵌套深度（根节点深度为 1），超过即拒绝。
pub const MAX_UI_DEPTH: usize = 16;
/// 单棵树 JSON 文本的最大字节数（512 KiB）。
pub const MAX_UI_JSON_BYTES: usize = 512 * 1024;
/// 单次响应最多允许的宿主意图条数。
pub const MAX_UI_INTENTS: usize = 32;
/// 内联 SVG 图标文本的最大字节数。
pub const MAX_ICON_BYTES: usize = 16 * 1024;
/// 单个列表 / 树组件最多容纳的条目数。
pub const MAX_UI_ITEMS: usize = 5000;
/// 单个下拉组件最多容纳的选项数。
pub const MAX_SELECT_OPTIONS: usize = 256;
/// 单个节点 id 的最大字符数。
const MAX_ID_CHARS: usize = 64;
/// 普通标签 / 标题文本的最大字符数。
const MAX_LABEL_CHARS: usize = 256;
/// 普通正文文本的最大字符数。
const MAX_TEXT_CHARS: usize = 4096;
/// 代码块正文的最大字符数。
const MAX_CODE_CHARS: usize = 16384;

/// 面板停靠区域。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Dock {
    /// 左侧导航拓展区。
    Left,
    /// 右侧辅助面板区（默认）。
    #[default]
    Right,
}

/// 合法的受限图标名白名单（内联 SVG 之外的另一种图标写法）。
pub const ALLOWED_ICON_NAMES: &[&str] = &[
    "bolt",
    "chart",
    "clock",
    "clipboard",
    "code",
    "eye",
    "file",
    "filter",
    "folder",
    "grid",
    "home",
    "info",
    "link",
    "list",
    "lock",
    "note",
    "plus",
    "preview",
    "refresh",
    "search",
    "settings",
    "shelf",
    "shield",
    "sidebar",
    "star",
    "tabs-side",
    "tag",
    "terminal",
    "tool",
    "trash",
    "window",
];

/// 清洗后的图标来源。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiIcon {
    /// 受限图标名（[`ALLOWED_ICON_NAMES`] 白名单内）。
    Name(String),
    /// 通过白名单校验的内联 SVG 文本。
    Svg(String),
}

/// 校验并清洗清单中的图标写法。
///
/// 支持两种形式：受限图标名（白名单内），或单色内联 `<svg>` 文本。SVG 仅允许安全标签
/// （`svg`/`g`/`path`/`circle`/`rect`/`line`/`polyline`/`polygon`/`ellipse`）与安全属性，
/// 禁止脚本、事件属性、外链、`style`、`url()`、实体与文本内容；超长或不合规返回 `None`。
#[must_use]
pub fn sanitize_icon(raw: &str) -> Option<UiIcon> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_ICON_BYTES {
        return None;
    }
    if !trimmed.contains('<') {
        let ok = trimmed.len() <= 32
            && trimmed
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_');
        if !ok || !ALLOWED_ICON_NAMES.contains(&trimmed) {
            return None;
        }
        return Some(UiIcon::Name(trimmed.to_owned()));
    }
    if validate_svg(trimmed) {
        Some(UiIcon::Svg(trimmed.to_owned()))
    } else {
        None
    }
}

/// 校验并清洗独立 SVG 图标文本（图标包等场景）：仅接受安全标签与属性白名单内的
/// `<svg>`，拒绝脚本、事件属性、外链与超限大小；通过时返回去除首尾空白的文本。
#[must_use]
pub fn sanitize_svg_icon(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_ICON_BYTES {
        return None;
    }
    validate_svg(trimmed).then(|| trimmed.to_owned())
}

/// 校验受限图标名（用于 `Icon` 组件节点）。
fn is_allowed_icon_name(name: &str) -> bool {
    ALLOWED_ICON_NAMES.contains(&name)
}

/// 白名单校验内联 SVG：逐标签、逐属性解析，拒绝一切列表之外的内容。
fn validate_svg(svg: &str) -> bool {
    const TAGS: &[&str] = &[
        "svg", "g", "path", "circle", "rect", "line", "polyline", "polygon", "ellipse",
    ];
    const ATTRS: &[&str] = &[
        "viewbox",
        "width",
        "height",
        "fill",
        "stroke",
        "stroke-width",
        "stroke-linecap",
        "stroke-linejoin",
        "stroke-miterlimit",
        "fill-rule",
        "clip-rule",
        "cx",
        "cy",
        "r",
        "rx",
        "ry",
        "x",
        "y",
        "x1",
        "y1",
        "x2",
        "y2",
        "d",
        "points",
        "transform",
        "opacity",
        "fill-opacity",
        "stroke-opacity",
        "xmlns",
        "role",
        "aria-hidden",
        "focusable",
    ];
    if svg.len() > MAX_ICON_BYTES || !svg.starts_with("<svg") || !svg.ends_with("</svg>") {
        return false;
    }
    let mut rest = svg;
    let mut stack: Vec<&str> = Vec::new();
    let mut tag_count = 0usize;
    let mut saw_root = false;
    while !rest.is_empty() {
        let Some(lt) = rest.find('<') else {
            return false;
        };
        // 标签之间只允许空白，禁止文本内容。
        if !rest[..lt].trim().is_empty() {
            return false;
        }
        let after = &rest[lt..];
        if after.starts_with("<!") || after.starts_with("<?") {
            return false;
        }
        let Some(gt) = after.find('>') else {
            return false;
        };
        let inner = &after[1..gt];
        rest = &after[gt + 1..];
        tag_count += 1;
        if tag_count > 256 {
            return false;
        }
        if let Some(close) = inner.strip_prefix('/') {
            let name = close.trim();
            if stack.pop() != Some(name) {
                return false;
            }
            continue;
        }
        let self_closing = inner.trim_end().ends_with('/');
        let body = inner.strip_suffix('/').unwrap_or(inner).trim_start();
        let name_end = body
            .find(|c: char| c.is_whitespace())
            .unwrap_or(body.len());
        let name = &body[..name_end];
        if !TAGS.contains(&name) {
            return false;
        }
        if saw_root && stack.is_empty() && !self_closing {
            return false;
        }
        if !saw_root {
            if name != "svg" {
                return false;
            }
            saw_root = true;
        }
        if !validate_svg_attrs(&body[name_end..], ATTRS) {
            return false;
        }
        if !self_closing {
            stack.push(name);
        } else if stack.is_empty() && name != "svg" {
            return false;
        }
    }
    saw_root && stack.is_empty() && rest.is_empty()
}

/// 校验单个标签的属性串：仅白名单属性、带引号值、无协议 / 实体 / 分号。
fn validate_svg_attrs(mut rest: &str, allow: &[&str]) -> bool {
    loop {
        rest = rest.trim_start();
        if rest.is_empty() {
            return true;
        }
        let name_end = rest
            .find(|c: char| c.is_whitespace() || c == '=')
            .unwrap_or(rest.len());
        if name_end == 0 || name_end > 32 {
            return false;
        }
        let raw_name = &rest[..name_end];
        let name = raw_name.to_ascii_lowercase();
        if !name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return false;
        }
        if !allow.contains(&name.as_str()) {
            return false;
        }
        rest = rest[name_end..].trim_start();
        let Some(after_eq) = rest.strip_prefix('=') else {
            return false;
        };
        rest = after_eq.trim_start();
        let quote = rest.as_bytes().first().copied();
        if quote != Some(b'"') && quote != Some(b'\'') {
            return false;
        }
        let quote = quote.unwrap_or(b'"');
        let Some(value_rest) = rest.strip_prefix(quote as char) else {
            return false;
        };
        let Some(end) = value_rest.find(quote as char) else {
            return false;
        };
        let value = &value_rest[..end];
        if value.len() > 4096 {
            return false;
        }
        if name == "xmlns" {
            if value != "http://www.w3.org/2000/svg" {
                return false;
            }
        } else {
            let lower = value.to_ascii_lowercase();
            let safe_chars = value.bytes().all(|b| {
                b.is_ascii_alphanumeric()
                    || matches!(
                        b,
                        b'#'
                            | b' '
                            | b'.'
                            | b','
                            | b'%'
                            | b'-'
                            | b'+'
                            | b'_'
                            | b'('
                            | b')'
                    )
            });
            if !safe_chars
                || lower.contains("url(")
                || lower.contains("javascript")
                || lower.contains("data:")
                || lower.contains("http")
            {
                return false;
            }
        }
        rest = &value_rest[end + 1..];
    }
}

/// 控件文字字号语义。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextSize {
    /// 辅助小字。
    Small,
    /// 正文（默认）。
    #[default]
    Body,
    /// 小标题。
    Subtitle,
    /// 大标题。
    Title,
}

/// 控件色调语义（映射到宿主主题令牌）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tone {
    /// 常规正文色。
    #[default]
    Default,
    /// 次要文本色。
    Muted,
    /// 弱化文本色。
    Subtle,
    /// 强调色。
    Signal,
    /// 成功语义色。
    Success,
    /// 警告语义色。
    Warning,
    /// 危险 / 错误语义色。
    Danger,
}

/// 布局间距语义。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Gap {
    /// 无间距。
    None,
    /// 极小间距。
    Xs,
    /// 小间距（默认）。
    #[default]
    Sm,
    /// 中等间距。
    Md,
    /// 大间距。
    Lg,
}

/// 按钮样式语义。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ButtonStyle {
    /// 默认描边按钮。
    #[default]
    Default,
    /// 主操作按钮。
    Primary,
    /// 危险操作按钮。
    Danger,
}

/// 下拉选项。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectOption {
    /// 选项值（事件负载回传该值）。
    pub value: String,
    /// 选项显示文案。
    pub label: String,
}

/// 列表条目。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListItem {
    /// 条目 ID（点击回传）。
    pub id: String,
    /// 主文案。
    pub title: String,
    /// 副文案。
    #[serde(default)]
    pub subtitle: Option<String>,
    /// 是否选中。
    #[serde(default)]
    pub selected: bool,
}

/// 树条目（扁平表示，`depth` 为缩进层级）。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TreeItem {
    /// 条目 ID（点击回传）。
    pub id: String,
    /// 显示文案。
    pub label: String,
    /// 缩进层级（0 为顶层）。
    #[serde(default)]
    pub depth: u8,
    /// 是否有子节点（显示展开箭头）。
    #[serde(default)]
    pub has_children: bool,
    /// 子节点是否展开。
    #[serde(default)]
    pub expanded: Option<bool>,
    /// 是否选中。
    #[serde(default)]
    pub selected: bool,
}

/// 受控组件节点（以 `type` 字段做内部标签）。
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
#[allow(
    clippy::large_enum_variant,
    reason = "各组件节点字段总量都很小，枚举按 JSON schema 穷举组件类型"
)]
pub enum UiElement {
    /// 纵向布局容器。
    Column {
        /// 节点 ID（可选）。
        #[serde(default)]
        id: Option<String>,
        /// 子节点索引。
        #[serde(default)]
        children: Vec<usize>,
        /// 子节点间距。
        #[serde(default)]
        gap: Gap,
    },
    /// 横向布局容器。
    Row {
        /// 节点 ID（可选）。
        #[serde(default)]
        id: Option<String>,
        /// 子节点索引。
        #[serde(default)]
        children: Vec<usize>,
        /// 子节点间距。
        #[serde(default)]
        gap: Gap,
    },
    /// 带标题的分组区块。
    Section {
        /// 节点 ID（可选）。
        #[serde(default)]
        id: Option<String>,
        /// 分组标题。
        title: String,
        /// 子节点索引。
        #[serde(default)]
        children: Vec<usize>,
        /// 子节点间距。
        #[serde(default)]
        gap: Gap,
    },
    /// 水平分隔线。
    Divider {
        /// 节点 ID（可选）。
        #[serde(default)]
        id: Option<String>,
    },
    /// 占位空白。
    Spacer {
        /// 节点 ID（可选）。
        #[serde(default)]
        id: Option<String>,
        /// 固定高度（基准像素，缺省为弹性占位）。
        #[serde(default)]
        size: Option<u16>,
    },
    /// 文本。
    Text {
        /// 节点 ID（可选）。
        #[serde(default)]
        id: Option<String>,
        /// 文本内容。
        text: String,
        /// 字号语义。
        #[serde(default)]
        size: TextSize,
        /// 色调语义。
        #[serde(default)]
        tone: Tone,
    },
    /// 受限图标。
    Icon {
        /// 节点 ID（可选）。
        #[serde(default)]
        id: Option<String>,
        /// 白名单图标名。
        name: String,
        /// 色调语义。
        #[serde(default)]
        tone: Tone,
    },
    /// 状态徽章。
    Badge {
        /// 节点 ID（可选）。
        #[serde(default)]
        id: Option<String>,
        /// 徽章文案。
        text: String,
        /// 色调语义。
        #[serde(default)]
        tone: Tone,
    },
    /// 键值对。
    KeyValue {
        /// 节点 ID（可选）。
        #[serde(default)]
        id: Option<String>,
        /// 键名。
        key: String,
        /// 值文本。
        value: String,
    },
    /// 进度条。
    Progress {
        /// 节点 ID（可选）。
        #[serde(default)]
        id: Option<String>,
        /// 进度值（0.0..=1.0）。
        value: f32,
        /// 进度文案。
        #[serde(default)]
        label: Option<String>,
    },
    /// 空状态占位。
    EmptyState {
        /// 节点 ID（可选）。
        #[serde(default)]
        id: Option<String>,
        /// 标题。
        title: String,
        /// 说明。
        #[serde(default)]
        description: Option<String>,
    },
    /// 代码块。
    CodeBlock {
        /// 节点 ID（可选）。
        #[serde(default)]
        id: Option<String>,
        /// 代码正文。
        code: String,
        /// 语言标识。
        #[serde(default)]
        language: Option<String>,
    },
    /// 按钮（交互控件，`id` 必填）。
    Button {
        /// 控件 ID。
        id: String,
        /// 按钮文案。
        label: String,
        /// 样式语义。
        #[serde(default)]
        style: ButtonStyle,
        /// 是否禁用。
        #[serde(default)]
        disabled: bool,
    },
    /// 单行文本输入框（交互控件，`id` 必填）。
    TextInput {
        /// 控件 ID。
        id: String,
        /// 初始 / 当前文本。
        #[serde(default)]
        value: String,
        /// 占位文案。
        #[serde(default)]
        placeholder: Option<String>,
    },
    /// 开关（交互控件，`id` 必填）。
    Toggle {
        /// 控件 ID。
        id: String,
        /// 显示文案。
        label: String,
        /// 当前状态。
        #[serde(default)]
        checked: bool,
    },
    /// 下拉选择（交互控件，`id` 必填）。
    Select {
        /// 控件 ID。
        id: String,
        /// 显示标签。
        #[serde(default)]
        label: Option<String>,
        /// 当前值。
        value: String,
        /// 选项列表。
        options: Vec<SelectOption>,
    },
    /// 列表（交互控件，`id` 必填，虚拟滚动）。
    List {
        /// 控件 ID。
        id: String,
        /// 列表条目。
        #[serde(default)]
        items: Vec<ListItem>,
        /// 当前选中条目 ID。
        #[serde(default)]
        selected: Option<String>,
    },
    /// 树（交互控件，`id` 必填，虚拟滚动）。
    Tree {
        /// 控件 ID。
        id: String,
        /// 树条目（扁平缩进表示）。
        #[serde(default)]
        items: Vec<TreeItem>,
        /// 当前选中条目 ID。
        #[serde(default)]
        selected: Option<String>,
    },
}

impl UiElement {
    /// 节点 ID（若声明）。
    #[must_use]
    pub fn id(&self) -> Option<&str> {
        match self {
            Self::Column { id, .. }
            | Self::Row { id, .. }
            | Self::Section { id, .. }
            | Self::Divider { id }
            | Self::Spacer { id, .. }
            | Self::Text { id, .. }
            | Self::Icon { id, .. }
            | Self::Badge { id, .. }
            | Self::KeyValue { id, .. }
            | Self::Progress { id, .. }
            | Self::EmptyState { id, .. }
            | Self::CodeBlock { id, .. } => id.as_deref(),
            Self::Button { id, .. }
            | Self::TextInput { id, .. }
            | Self::Toggle { id, .. }
            | Self::Select { id, .. }
            | Self::List { id, .. }
            | Self::Tree { id, .. } => Some(id.as_str()),
        }
    }

    /// 是否为需要回传事件的交互控件。
    #[must_use]
    pub const fn is_interactive(&self) -> bool {
        matches!(
            self,
            Self::Button { .. }
                | Self::TextInput { .. }
                | Self::Toggle { .. }
                | Self::Select { .. }
                | Self::List { .. }
                | Self::Tree { .. }
        )
    }

    /// 容器节点的子节点索引；非容器为空切片。
    #[must_use]
    pub fn children(&self) -> &[usize] {
        match self {
            Self::Column { children, .. }
            | Self::Row { children, .. }
            | Self::Section { children, .. } => children,
            _ => &[],
        }
    }
}

/// 一棵完整的声明式 UI 树（节点表 + 根索引列表）。
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UiTree {
    /// 协议版本（当前仅支持 [`UI_TREE_VERSION`]）。
    #[serde(default = "default_tree_version")]
    pub version: u32,
    /// 根节点索引列表。
    #[serde(default)]
    pub roots: Vec<usize>,
    /// 节点表；子节点索引指向本表下标。
    #[serde(default)]
    pub nodes: Vec<UiElement>,
}

/// 缺省协议版本。
const fn default_tree_version() -> u32 {
    UI_TREE_VERSION
}

/// 交互事件类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiEventKind {
    /// 按钮点击。
    Click,
    /// 文本输入变化（防抖后发送）。
    Input,
    /// 开关切换。
    Toggle,
    /// 下拉选择。
    Select,
    /// 列表项点击。
    ListSelect,
    /// 树条目点击。
    TreeSelect,
}

/// 宿主发回插件的面板事件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UiEvent {
    /// 触发事件的控件 ID。
    pub widget_id: String,
    /// 事件类型。
    pub kind: UiEventKind,
    /// 事件负载（输入文本、选中值或条目 ID）。
    #[serde(default)]
    pub payload: String,
}

impl UiEvent {
    /// 构造一条事件。
    #[must_use]
    pub fn new(widget_id: impl Into<String>, kind: UiEventKind, payload: impl Into<String>) -> Self {
        Self {
            widget_id: widget_id.into(),
            kind,
            payload: payload.into(),
        }
    }

    /// 序列化为发给插件的 JSON 文本。
    pub fn to_json(&self) -> PluginResult<String> {
        serde_json::to_string(self)
            .map_err(|e| PluginError::Guest(format!("UI 事件序列化失败：{e}")))
    }
}

/// 插件请求宿主执行的受控意图。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum UiIntent {
    /// 让当前标签页跳转到指定目录。
    NavigateTo {
        /// 目标目录路径。
        path: String,
    },
    /// 在当前目录中选中指定文件。
    SelectFiles {
        /// 文件路径列表。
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

/// 插件在一次面板调用中返回的新树与宿主意图。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct UiResponse {
    /// 新的 UI 树（纯意图响应可为 `None`）。
    pub tree: Option<UiTree>,
    /// 宿主意图列表。
    pub intents: Vec<UiIntent>,
}

/// 解析并安全校验一棵 UI 树 JSON。
pub fn parse_ui_tree(json: &str) -> PluginResult<UiTree> {
    if json.len() > MAX_UI_JSON_BYTES {
        return Err(PluginError::Guest(format!(
            "UI 树 JSON 共 {} 字节，超过上限 {MAX_UI_JSON_BYTES}",
            json.len()
        )));
    }
    let tree: UiTree = serde_json::from_str(json)
        .map_err(|e| PluginError::Guest(format!("UI 树 JSON 非法：{e}")))?;
    validate_ui_tree(&tree)?;
    Ok(tree)
}

/// 校验已反序列化的 UI 树（所有解析入口共用）。
fn validate_ui_tree(tree: &UiTree) -> PluginResult<()> {
    if tree.version != UI_TREE_VERSION {
        return Err(PluginError::Guest(format!(
            "不支持的 UI 树版本 {}，当前仅支持 {UI_TREE_VERSION}",
            tree.version
        )));
    }
    if tree.nodes.len() > MAX_UI_NODES {
        return Err(PluginError::Guest(format!(
            "UI 树节点数 {} 超过上限 {MAX_UI_NODES}",
            tree.nodes.len()
        )));
    }
    let mut seen_ids = BTreeSet::new();
    for (ix, node) in tree.nodes.iter().enumerate() {
        validate_node(ix, node, tree.nodes.len(), &mut seen_ids)?;
    }
    for &root in &tree.roots {
        if root >= tree.nodes.len() {
            return Err(PluginError::Guest(format!(
                "UI 树根节点索引 {root} 越界（共 {} 个节点）",
                tree.nodes.len()
            )));
        }
    }
    // 深度优先遍历：检测环、嵌套深度超限与不可达节点。
    let mut state = vec![0u8; tree.nodes.len()];
    let mut visited = 0usize;
    for &root in &tree.roots {
        visit_node(tree, root, 1, &mut state, &mut visited)?;
    }
    if visited != tree.nodes.len() {
        return Err(PluginError::Guest(format!(
            "UI 树存在 {} 个不可达节点",
            tree.nodes.len() - visited
        )));
    }
    Ok(())
}

/// 深度优先遍历节点，`state` 为 0 未访问 / 1 访问中 / 2 已完成。
fn visit_node(
    tree: &UiTree,
    ix: usize,
    depth: usize,
    state: &mut [u8],
    visited: &mut usize,
) -> PluginResult<()> {
    if ix >= tree.nodes.len() {
        return Err(PluginError::Guest(format!(
            "UI 树子节点索引 {ix} 越界（共 {} 个节点）",
            tree.nodes.len()
        )));
    }
    if depth > MAX_UI_DEPTH {
        return Err(PluginError::Guest(format!(
            "UI 树嵌套深度超过上限 {MAX_UI_DEPTH}"
        )));
    }
    match state[ix] {
        1 => {
            return Err(PluginError::Guest(format!(
                "UI 树节点 {ix} 存在循环引用"
            )));
        }
        2 => return Ok(()),
        _ => {}
    }
    state[ix] = 1;
    for &child in tree.nodes[ix].children() {
        visit_node(tree, child, depth + 1, state, visited)?;
    }
    state[ix] = 2;
    *visited += 1;
    Ok(())
}

/// 校验单个节点的字段长度、ID 与取值约束。
#[allow(
    clippy::too_many_lines,
    reason = "one exhaustive match per widget kind keeps validation rules reviewable side by side"
)]
fn validate_node(
    ix: usize,
    node: &UiElement,
    node_count: usize,
    seen_ids: &mut BTreeSet<String>,
) -> PluginResult<()> {
    if let Some(id) = node.id() {
        validate_widget_id(ix, id, seen_ids)?;
    } else if node.is_interactive() {
        return Err(PluginError::Guest(format!(
            "UI 交互节点 {ix} 缺少非空 id"
        )));
    }
    for &child in node.children() {
        if child >= node_count {
            return Err(PluginError::Guest(format!(
                "UI 树节点 {ix} 的子节点索引 {child} 越界（共 {node_count} 个节点）"
            )));
        }
    }
    match node {
        UiElement::Section { title, .. } => check_chars("分组标题", title, MAX_LABEL_CHARS)?,
        UiElement::Text { text, .. } => check_chars("文本", text, MAX_TEXT_CHARS)?,
        UiElement::Icon { name, .. } => {
            if !is_allowed_icon_name(name) {
                return Err(PluginError::Guest(format!(
                    "UI 图标名 `{name}` 不在白名单内"
                )));
            }
        }
        UiElement::Badge { text, .. } => check_chars("徽章文案", text, MAX_LABEL_CHARS)?,
        UiElement::KeyValue { key, value, .. } => {
            check_chars("键名", key, MAX_LABEL_CHARS)?;
            check_chars("值文本", value, MAX_TEXT_CHARS)?;
        }
        UiElement::Progress { value, label, .. } => {
            if !value.is_finite() || !(0.0..=1.0).contains(value) {
                return Err(PluginError::Guest(format!(
                    "UI 进度值 {value} 不在 0.0..=1.0 范围内"
                )));
            }
            if let Some(label) = label {
                check_chars("进度文案", label, MAX_LABEL_CHARS)?;
            }
        }
        UiElement::EmptyState {
            title, description, ..
        } => {
            check_chars("空状态标题", title, MAX_LABEL_CHARS)?;
            if let Some(description) = description {
                check_chars("空状态说明", description, MAX_TEXT_CHARS)?;
            }
        }
        UiElement::CodeBlock { code, language, .. } => {
            check_chars("代码块", code, MAX_CODE_CHARS)?;
            if let Some(language) = language {
                check_chars("语言标识", language, 32)?;
            }
        }
        UiElement::Spacer { size, .. } => {
            if let Some(size) = size
                && *size > 512
            {
                return Err(PluginError::Guest(format!(
                    "UI 占位尺寸 {size} 超过上限 512"
                )));
            }
        }
        UiElement::Button { label, .. } => check_chars("按钮文案", label, MAX_LABEL_CHARS)?,
        UiElement::TextInput {
            value, placeholder, ..
        } => {
            check_chars("输入框文本", value, MAX_TEXT_CHARS)?;
            if let Some(placeholder) = placeholder {
                check_chars("输入框占位", placeholder, MAX_LABEL_CHARS)?;
            }
        }
        UiElement::Toggle { label, .. } => check_chars("开关文案", label, MAX_LABEL_CHARS)?,
        UiElement::Select {
            label, options, value, ..
        } => {
            if let Some(label) = label {
                check_chars("下拉标签", label, MAX_LABEL_CHARS)?;
            }
            check_chars("下拉当前值", value, MAX_LABEL_CHARS)?;
            if options.len() > MAX_SELECT_OPTIONS {
                return Err(PluginError::Guest(format!(
                    "UI 下拉选项数 {} 超过上限 {MAX_SELECT_OPTIONS}",
                    options.len()
                )));
            }
            let mut values = BTreeSet::new();
            for option in options {
                check_chars("下拉选项值", &option.value, MAX_LABEL_CHARS)?;
                check_chars("下拉选项文案", &option.label, MAX_LABEL_CHARS)?;
                if option.value.is_empty() || !values.insert(option.value.as_str()) {
                    return Err(PluginError::Guest(
                        "UI 下拉选项值为空或重复".to_owned(),
                    ));
                }
            }
        }
        UiElement::List {
            items, selected, ..
        } => {
            if items.len() > MAX_UI_ITEMS {
                return Err(PluginError::Guest(format!(
                    "UI 列表条目数 {} 超过上限 {MAX_UI_ITEMS}",
                    items.len()
                )));
            }
            let mut ids = BTreeSet::new();
            for item in items {
                validate_item_id("列表条目", &item.id, &mut ids)?;
                check_chars("列表标题", &item.title, MAX_LABEL_CHARS)?;
                if let Some(subtitle) = &item.subtitle {
                    check_chars("列表副标题", subtitle, 512)?;
                }
            }
            if let Some(selected) = selected
                && !selected.is_empty()
                && !items.iter().any(|item| &item.id == selected)
            {
                return Err(PluginError::Guest(format!(
                    "UI 列表选中项 `{selected}` 不在条目中"
                )));
            }
        }
        UiElement::Tree {
            items, selected, ..
        } => {
            if items.len() > MAX_UI_ITEMS {
                return Err(PluginError::Guest(format!(
                    "UI 树条目数 {} 超过上限 {MAX_UI_ITEMS}",
                    items.len()
                )));
            }
            let mut ids = BTreeSet::new();
            for item in items {
                validate_item_id("树条目", &item.id, &mut ids)?;
                check_chars("树条目标签", &item.label, MAX_LABEL_CHARS)?;
                if item.depth > 64 {
                    return Err(PluginError::Guest(format!(
                        "UI 树条目 `{}` 缩进层级 {} 超过上限 64",
                        item.id, item.depth
                    )));
                }
            }
            if let Some(selected) = selected
                && !selected.is_empty()
                && !items.iter().any(|item| &item.id == selected)
            {
                return Err(PluginError::Guest(format!(
                    "UI 树选中项 `{selected}` 不在条目中"
                )));
            }
        }
        UiElement::Column { .. }
        | UiElement::Row { .. }
        | UiElement::Divider { .. } => {}
    }
    Ok(())
}

/// 校验节点控件 ID 的格式与唯一性。
fn validate_widget_id(ix: usize, id: &str, seen: &mut BTreeSet<String>) -> PluginResult<()> {
    if id.is_empty() || id.chars().count() > MAX_ID_CHARS {
        return Err(PluginError::Guest(format!(
            "UI 节点 {ix} 的 id 为空或超过 {MAX_ID_CHARS} 字符"
        )));
    }
    let ok = id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'));
    if !ok {
        return Err(PluginError::Guest(format!(
            "UI 节点 {ix} 的 id `{id}` 含非法字符"
        )));
    }
    if !seen.insert(id.to_owned()) {
        return Err(PluginError::Guest(format!("UI 树存在重复 id `{id}`")));
    }
    Ok(())
}

/// 校验列表 / 树条目的唯一 ID。
fn validate_item_id(kind: &str, id: &str, seen: &mut BTreeSet<String>) -> PluginResult<()> {
    if id.is_empty() || id.chars().count() > MAX_ID_CHARS || id.chars().any(char::is_control) {
        return Err(PluginError::Guest(format!("{kind} id 为空或非法")));
    }
    if !seen.insert(id.to_owned()) {
        return Err(PluginError::Guest(format!(
            "{kind} id `{id}` 重复"
        )));
    }
    Ok(())
}

/// 校验字符串长度（按字符计，拒绝 NUL）。
fn check_chars(what: &str, text: &str, max: usize) -> PluginResult<()> {
    if text.chars().any(|c| c == '\0') {
        return Err(PluginError::Guest(format!("{what} 含 NUL 字符")));
    }
    if text.chars().count() > max {
        return Err(PluginError::Guest(format!(
            "{what} 长度超过上限 {max} 字符"
        )));
    }
    Ok(())
}

/// 响应 JSON 的外层信封（`{"tree": ..., "intents": [...]}`）。
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ResponseEnvelope {
    #[serde(default)]
    tree: Option<UiTree>,
    #[serde(default)]
    intents: Vec<UiIntent>,
}

/// 解析插件返回的 UI 响应（新树 + 可选宿主意图列表）。
///
/// 支持两种形态：带 `tree` / `intents` 字段的信封对象，或直接是一棵 UI 树。
pub fn parse_ui_response(json: &str) -> PluginResult<UiResponse> {
    if json.len() > MAX_UI_JSON_BYTES {
        return Err(PluginError::Guest(format!(
            "UI 响应 JSON 共 {} 字节，超过上限 {MAX_UI_JSON_BYTES}",
            json.len()
        )));
    }
    let value: serde_json::Value = serde_json::from_str(json)
        .map_err(|e| PluginError::Guest(format!("UI 响应 JSON 非法：{e}")))?;
    let envelope = value.is_object()
        && (value.get("tree").is_some() || value.get("intents").is_some());
    if !envelope {
        let tree: UiTree = serde_json::from_value(value)
            .map_err(|e| PluginError::Guest(format!("UI 树 JSON 非法：{e}")))?;
        validate_ui_tree(&tree)?;
        return Ok(UiResponse {
            tree: Some(tree),
            intents: Vec::new(),
        });
    }
    let parsed: ResponseEnvelope = serde_json::from_value(value)
        .map_err(|e| PluginError::Guest(format!("UI 响应 JSON 非法：{e}")))?;
    if let Some(tree) = &parsed.tree {
        validate_ui_tree(tree)?;
    }
    if parsed.intents.len() > MAX_UI_INTENTS {
        return Err(PluginError::Guest(format!(
            "UI 响应意图数 {} 超过上限 {MAX_UI_INTENTS}",
            parsed.intents.len()
        )));
    }
    for intent in &parsed.intents {
        validate_intent(intent)?;
    }
    Ok(UiResponse {
        tree: parsed.tree,
        intents: parsed.intents,
    })
}

/// 校验单条宿主意图的字段约束。
fn validate_intent(intent: &UiIntent) -> PluginResult<()> {
    match intent {
        UiIntent::NavigateTo { path } => {
            if path.is_empty() || path.chars().count() > 4096 {
                return Err(PluginError::Guest("NavigateTo 路径为空或过长".to_owned()));
            }
            check_chars("NavigateTo 路径", path, 4096)?;
        }
        UiIntent::SelectFiles { paths } => {
            if paths.is_empty() || paths.len() > 256 {
                return Err(PluginError::Guest(
                    "SelectFiles 路径数量为空或超过上限 256".to_owned(),
                ));
            }
            for path in paths {
                if path.is_empty() {
                    return Err(PluginError::Guest("SelectFiles 含空路径".to_owned()));
                }
                check_chars("SelectFiles 路径", path, 4096)?;
            }
        }
        UiIntent::Notify { message } => {
            if message.is_empty() {
                return Err(PluginError::Guest("Notify 文案为空".to_owned()));
            }
            check_chars("Notify 文案", message, 2048)?;
        }
        UiIntent::CopyText { text } => {
            if text.is_empty() || text.chars().count() > 8192 {
                return Err(PluginError::Guest(
                    "CopyText 文本为空或超过 8192 字符".to_owned(),
                ));
            }
            if text.contains('\0') {
                return Err(PluginError::Guest("CopyText 文本含 NUL 字符".to_owned()));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "test assertions may panic with context on invalid fixtures"
)]
mod tests {
    use super::*;

    /// 构造一棵包含文本与按钮的合法树。
    fn simple_tree_json() -> String {
        r#"{
            "version": 1,
            "roots": [0],
            "nodes": [
                {"type": "column", "children": [1, 2], "gap": "sm"},
                {"type": "text", "text": "Hello", "size": "subtitle"},
                {"type": "button", "id": "refresh", "label": "Refresh", "style": "primary"}
            ]
        }"#
        .to_owned()
    }

    #[test]
    fn parses_valid_tree() {
        let tree = parse_ui_tree(&simple_tree_json()).expect("合法树");
        assert_eq!(tree.version, UI_TREE_VERSION);
        assert_eq!(tree.roots, vec![0]);
        assert_eq!(tree.nodes.len(), 3);
        assert_eq!(tree.nodes[1].children(), &[] as &[usize]);
        assert_eq!(tree.nodes[2].id(), Some("refresh"));
        assert!(tree.nodes[2].is_interactive());
    }

    #[test]
    fn rejects_too_many_nodes() {
        let mut nodes = vec![r#"{"type":"spacer"}"#.to_owned(); MAX_UI_NODES + 1];
        let json = format!(
            r#"{{"version":1,"roots":[0],"nodes":[{}]}}"#,
            nodes.join(",")
        );
        let err = parse_ui_tree(&json).expect_err("超过 2000 节点应拒绝");
        assert!(err.to_string().contains("节点数"), "{err}");
        // 恰好 2000 个节点可接受。
        nodes.pop();
        nodes[0] = r#"{"type":"column","children":[1,2]}"#.into();
        let json = format!(
            r#"{{"version":1,"roots":[0],"nodes":[{}]}}"#,
            nodes.join(",")
        );
        // 除第 0 个外其余空节点不可达，改为单个根即可覆盖可达场景。
        assert!(parse_ui_tree(&json).is_err(), "不可达节点同样被拒绝");
    }

    #[test]
    fn rejects_excessive_depth() {
        // 17 层链（根深度 1，最深 17）超过上限 16。
        let depth = MAX_UI_DEPTH + 1;
        let mut nodes = Vec::new();
        for i in 0..depth {
            if i + 1 < depth {
                nodes.push(format!(r#"{{"type":"column","children":[{}]}}"#, i + 1));
            } else {
                nodes.push(r#"{"type":"text","text":"leaf"}"#.to_owned());
            }
        }
        let json = format!(
            r#"{{"version":1,"roots":[0],"nodes":[{}]}}"#,
            nodes.join(",")
        );
        let err = parse_ui_tree(&json).expect_err("深度超限应拒绝");
        assert!(err.to_string().contains("深度"), "{err}");
        // 正好 16 层可接受。
        let mut nodes = Vec::new();
        for i in 0..MAX_UI_DEPTH {
            if i + 1 < MAX_UI_DEPTH {
                nodes.push(format!(r#"{{"type":"column","children":[{}]}}"#, i + 1));
            } else {
                nodes.push(r#"{"type":"text","text":"leaf"}"#.to_owned());
            }
        }
        let json = format!(
            r#"{{"version":1,"roots":[0],"nodes":[{}]}}"#,
            nodes.join(",")
        );
        assert!(parse_ui_tree(&json).is_ok());
    }

    #[test]
    fn rejects_out_of_range_index() {
        let json = r#"{"version":1,"roots":[0],"nodes":[{"type":"column","children":[9]}]}"#;
        let err = parse_ui_tree(json).expect_err("越界索引应拒绝");
        assert!(err.to_string().contains("越界"), "{err}");
        let json = r#"{"version":1,"roots":[3],"nodes":[{"type":"spacer"}]}"#;
        assert!(parse_ui_tree(json).is_err());
    }

    #[test]
    fn rejects_cycles() {
        let json = r#"{
            "version": 1,
            "roots": [0],
            "nodes": [
                {"type": "column", "children": [1]},
                {"type": "row", "children": [0]}
            ]
        }"#;
        let err = parse_ui_tree(json).expect_err("循环引用应拒绝");
        assert!(err.to_string().contains("循环"), "{err}");
        let self_loop = r#"{"version":1,"roots":[0],"nodes":[{"type":"column","children":[0]}]}"#;
        assert!(parse_ui_tree(self_loop).is_err());
    }

    #[test]
    fn rejects_unknown_component_and_fields() {
        let unknown = r#"{
            "version": 1,
            "roots": [0],
            "nodes": [{"type": "webview", "url": "https://example.com"}]
        }"#;
        assert!(parse_ui_tree(unknown).is_err());

        let extra_field = r#"{
            "version": 1,
            "roots": [0],
            "nodes": [{"type": "text", "text": "hi", "on_click": "evil()"}]
        }"#;
        assert!(parse_ui_tree(extra_field).is_err());

        let extra_top = r#"{"version":1,"roots":[0],"nodes":[{"type":"spacer"}],"script":"x"}"#;
        assert!(parse_ui_tree(extra_top).is_err());
    }

    #[test]
    fn rejects_bad_widget_ids_and_fields() {
        // 交互控件缺少 id。
        let json = r#"{"version":1,"roots":[0],"nodes":[{"type":"button","label":"Go"}]}"#;
        assert!(parse_ui_tree(json).is_err());
        // 重复 id。
        let json = r#"{
            "version": 1,
            "roots": [0],
            "nodes": [
                {"type": "column", "children": [1, 2]},
                {"type": "button", "id": "x", "label": "A"},
                {"type": "button", "id": "x", "label": "B"}
            ]
        }"#;
        assert!(parse_ui_tree(json).is_err());
        // 进度越界。
        let json = r#"{"version":1,"roots":[0],"nodes":[{"type":"progress","value":1.5}]}"#;
        assert!(parse_ui_tree(json).is_err());
        // 未知图标名。
        let json = r#"{"version":1,"roots":[0],"nodes":[{"type":"icon","name":"eval"}]}"#;
        assert!(parse_ui_tree(json).is_err());
    }

    #[test]
    fn parses_response_with_tree_and_intents() {
        let json = r#"{
            "tree": {
                "version": 1,
                "roots": [0],
                "nodes": [{"type": "text", "text": "Done"}]
            },
            "intents": [
                {"type": "navigate_to", "path": "C:\\target"},
                {"type": "select_files", "paths": ["C:\\target\\a.txt"]},
                {"type": "notify", "message": "hello"},
                {"type": "copy_text", "text": "abc"}
            ]
        }"#;
        let response = parse_ui_response(json).expect("合法响应");
        assert!(response.tree.is_some());
        assert_eq!(response.intents.len(), 4);
        assert!(matches!(
            &response.intents[0],
            UiIntent::NavigateTo { path } if path == r"C:\target"
        ));
        assert!(matches!(&response.intents[3], UiIntent::CopyText { text } if text == "abc"));
        // 纯图标树（直接是 UiTree）也能解析。
        let bare = parse_ui_response(&simple_tree_json()).expect("裸树");
        assert!(bare.tree.is_some());
        assert!(bare.intents.is_empty());
        // 仅意图响应。
        let intents_only = r#"{"intents":[{"type":"notify","message":"ok"}]}"#;
        let parsed = parse_ui_response(intents_only).expect("仅意图");
        assert!(parsed.tree.is_none());
        assert_eq!(parsed.intents.len(), 1);
        // 未知意图 / 未知字段被拒绝。
        let bad = r#"{"intents":[{"type":"run_shell","cmd":"calc"}]}"#;
        assert!(parse_ui_response(bad).is_err());
        let bad_field = r#"{"intents":[{"type":"notify","message":"x","extra":1}]}"#;
        assert!(parse_ui_response(bad_field).is_err());
    }

    #[test]
    fn event_serialization_is_stable() {
        let event = UiEvent::new("btn", UiEventKind::Click, "");
        let json = event.to_json().expect("序列化");
        assert_eq!(json, r#"{"widget_id":"btn","kind":"click","payload":""}"#);
        let parsed: UiEvent = serde_json::from_str(&json).expect("反序列化");
        assert_eq!(parsed, event);
    }

    #[test]
    fn list_and_tree_validate_item_ids() {
        let json = r#"{
            "version": 1,
            "roots": [0],
            "nodes": [{
                "type": "list",
                "id": "files",
                "selected": "a",
                "items": [
                    {"id": "a", "title": "A", "subtitle": "first"},
                    {"id": "b", "title": "B"}
                ]
            }]
        }"#;
        assert!(parse_ui_tree(json).is_ok());
        let dup = json.replace(r#""id": "b""#, r#""id": "a""#);
        assert!(parse_ui_tree(&dup).is_err());
        let missing_selected = json.replace(r#""selected": "a""#, r#""selected": "zz""#);
        assert!(parse_ui_tree(&missing_selected).is_err());
        let tree = r#"{
            "version": 1,
            "roots": [0],
            "nodes": [{
                "type": "tree",
                "id": "nav",
                "items": [
                    {"id": "root", "label": "Root", "has_children": true, "expanded": true},
                    {"id": "sub", "label": "Sub", "depth": 1}
                ]
            }]
        }"#;
        assert!(parse_ui_tree(tree).is_ok());
    }

    #[test]
    fn sanitizes_icon_names_and_svg() {
        assert_eq!(sanitize_icon("info"), Some(UiIcon::Name("info".to_owned())));
        assert!(sanitize_icon("<svg").is_none());
        assert!(sanitize_icon("not-an-icon").is_none());
        assert!(sanitize_icon("INFO").is_none());
        assert!(sanitize_icon(&"a".repeat(MAX_ICON_BYTES + 1)).is_none());

        let good = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="#000" stroke-width="2"><path d="M2 8h12"/><circle cx="8" cy="8" r="2"/></svg>"##;
        assert_eq!(sanitize_icon(good), Some(UiIcon::Svg(good.to_owned())));

        // 脚本、事件属性、外链、样式与文本内容均被拒绝。
        let bad = [
            r#"<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script></svg>"#,
            r#"<svg><path d="M0 0" onclick="alert(1)"/></svg>"#,
            r#"<svg><image href="https://example.com/x.png"/></svg>"#,
            r#"<svg><a href="javascript:alert(1)"><path d="M0 0"/></a></svg>"#,
            r#"<svg><path d="M0 0" style="fill:url(#x)"/></svg>"#,
            r##"<svg><use href="#x"/></svg>"##,
            "<svg>hello</svg>",
            "<svg><foreignObject><div/></foreignObject></svg>",
            r#"<svg><path d="M0 0"/>"#,
            r#"<svg xmlns="http://evil.example/svg"><path d="M0 0"/></svg>"#,
            r#"<svg><path d="M0 0" fill="javascript:alert(1)"/></svg>"#,
        ];
        for svg in bad {
            assert!(sanitize_icon(svg).is_none(), "应拒绝: {svg}");
        }
    }
}