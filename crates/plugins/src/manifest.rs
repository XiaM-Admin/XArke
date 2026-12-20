//! `plugin.toml` 清单的解析与校验。

use std::collections::BTreeMap;

use serde::Deserialize;

use crate::error::{PluginError, PluginResult};

/// 合法的插件 ID 最大长度（字节）。
const MAX_ID_LEN: usize = 64;
/// 合法的插件展示名最大长度（字节）。
const MAX_NAME_LEN: usize = 64;
/// 宿主当前支持的 WIT 契约版本。
pub const API_VERSION: &str = "1";
/// 插件可订阅的全部生命周期钩子事件名（白名单，按声明顺序展示）。
pub const HOOK_EVENTS: &[&str] = &[
    "on_startup",
    "on_dir_changed",
    "on_selection_changed",
    "on_files_created",
    "on_files_renamed",
    "on_files_deleted",
    "on_files_copied",
];

/// 插件包类型：逻辑插件需要 `plugin.wasm`，主题 / 图标包为纯数据插件。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PluginKind {
    /// 可执行组件插件（默认）。
    #[default]
    Logic,
    /// 纯数据主题包：`assets/theme.json`，无需 `plugin.wasm`。
    Theme,
    /// 纯数据文件图标包：`assets/icons.json` + `assets/icons/*.svg`，无需 `plugin.wasm`。
    IconPack,
}

impl PluginKind {
    /// 是否为纯数据插件（不需要可执行组件）。
    #[must_use]
    pub const fn is_data_only(self) -> bool {
        !matches!(self, Self::Logic)
    }
}

/// 一个完整解析后的插件清单（`plugin.toml`）。
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Manifest {
    /// 插件元信息。
    pub plugin: PluginMeta,
    /// 插件声明的能力权限，缺省全部关闭。
    #[serde(default)]
    pub permissions: Permissions,
    /// 插件声明贡献给宿主的扩展点，缺省为空。
    #[serde(default)]
    pub contributions: Contributions,
}

impl Manifest {
    /// 解析 TOML 文本为清单。
    pub fn from_toml_str(toml: &str) -> PluginResult<Self> {
        let manifest: Self =
            toml::from_str(toml).map_err(|e| PluginError::Manifest(e.to_string()))?;
        manifest.validate()?;
        Ok(manifest)
    }

    /// 校验清单的静态约束（ID、版本、`api_version`、域名白名单、贡献点 schema 等）。
    pub fn validate(&self) -> PluginResult<()> {
        self.plugin.validate_id()?;
        self.plugin.validate_name()?;
        self.plugin.validate_version()?;
        self.permissions.validate()?;
        self.contributions.validate()?;
        if !self.contributions.hooks.is_empty() && !self.permissions.hooks {
            return Err(PluginError::Manifest(
                "声明 hooks 贡献点必须开启 permissions.hooks".to_owned(),
            ));
        }
        Ok(())
    }

    /// 插件包类型。
    #[must_use]
    pub const fn kind(&self) -> PluginKind {
        self.plugin.kind
    }

    /// 是否为纯数据插件（主题 / 图标包，不需要 `plugin.wasm`）。
    #[must_use]
    pub const fn is_data_only(&self) -> bool {
        self.plugin.kind.is_data_only()
    }

    /// 返回清单声明的是否为预发布版本（用于开发者模式豁免）。
    #[must_use]
    pub fn is_prerelease(&self) -> bool {
        self.plugin
            .version
            .parse::<semver::Version>()
            .is_ok_and(|v| !v.pre.is_empty())
    }
}

/// 插件元信息（`[plugin]` 段）。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct PluginMeta {
    /// 反域名插件 ID，例如 `com.arke.sample`。
    pub id: String,
    /// 展示名。
    pub name: String,
    /// `semver` 版本号。
    pub version: String,
    /// 简介，缺省为空。
    #[serde(default)]
    pub description: String,
    /// 作者，缺省为空。
    #[serde(default)]
    pub author: String,
    /// 宿主 WIT 契约版本，当前仅支持 `1`。
    pub api_version: String,
    /// 插件包类型，缺省为可执行逻辑插件。
    #[serde(default)]
    pub kind: PluginKind,
}

impl PluginMeta {
    /// 校验插件 ID：反域名、小写、长度受限（`^[a-z0-9][a-z0-9._-]{2,63}$`）。
    fn validate_id(&self) -> PluginResult<()> {
        let id = self.id.trim();
        if !(3..=MAX_ID_LEN).contains(&id.len()) {
            return Err(PluginError::InvalidId(format!(
                "ID 长度 {} 不在 3..={MAX_ID_LEN} 字节范围内",
                id.len()
            )));
        }
        let starts_alnum = id
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
        if !starts_alnum {
            return Err(PluginError::InvalidId(format!(
                "ID `{id}` 必须以小写字母或数字开头"
            )));
        }
        // 反域名：至少两段，段内仅小写字母/数字/连字符，段间用 `.` 分隔。
        if !id.contains('.') {
            return Err(PluginError::InvalidId(format!(
                "ID `{id}` 不是反域名形式（缺少 `.`）"
            )));
        }
        let valid = id.split('.').all(|seg| {
            !seg.is_empty()
                && seg
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        });
        if !valid {
            return Err(PluginError::InvalidId(format!(
                "ID `{id}` 只能包含小写字母、数字、连字符与 `.` 分隔符"
            )));
        }
        Ok(())
    }

    /// 校验展示名：非空且长度受限。
    fn validate_name(&self) -> PluginResult<()> {
        let name = self.name.trim();
        if name.is_empty() {
            return Err(PluginError::Manifest("插件名不能为空".to_owned()));
        }
        if name.len() > MAX_NAME_LEN {
            return Err(PluginError::Manifest(format!(
                "插件名长度 {0} 超过上限 {MAX_NAME_LEN}",
                name.len()
            )));
        }
        Ok(())
    }

    /// 校验版本号与 `api_version` 兼容性。
    fn validate_version(&self) -> PluginResult<()> {
        semver::Version::parse(self.version.trim())
            .map_err(|e| PluginError::Version(format!("版本 `{}` 非法：{e}", self.version)))?;
        if self.api_version.trim() != API_VERSION {
            return Err(PluginError::Version(format!(
                "不支持的 api_version `{}`，当前宿主仅支持 `{API_VERSION}`",
                self.api_version
            )));
        }
        Ok(())
    }
}

/// 插件声明的能力权限（`[permissions]` 段），默认全部关闭（deny-by-default）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
#[allow(clippy::struct_excessive_bools, reason = "权限字段按清单 schema 定义为布尔开关，需保持 TOML 结构稳定")]
pub struct Permissions {
    /// 允许按调用读取宿主要求授权（selected）的文件。
    #[serde(default)]
    pub fs_read_selected: bool,
    /// 允许按调用写入宿主要求授权（selected）的文件。
    #[serde(default)]
    pub fs_write_selected: bool,
    /// 允许在授权文件旁创建同名文件（兄弟文件）。
    #[serde(default)]
    pub fs_create_sibling: bool,
    /// 允许枚举宿主要求授权的目录。
    #[serde(default)]
    pub fs_read_dir: bool,
    /// 允许读写系统剪贴板。
    #[serde(default)]
    pub clipboard: bool,
    /// 允许系统通知。
    #[serde(default)]
    pub notify: bool,
    /// 允许使用插件私有持久化存储。
    #[serde(default)]
    pub storage: bool,
    /// 允许访问的 HTTPS 域名白名单（仅主机名）。
    #[serde(default)]
    pub net_hosts: Vec<String>,
    /// 允许更大的内存配额（从 128 MiB 提升到 512 MiB）。
    #[serde(default)]
    pub high_memory: bool,
    /// 允许订阅文件 / 导航生命周期事件钩子（`contributions.hooks`）。
    #[serde(default)]
    pub hooks: bool,
}

impl Permissions {
    /// 校验权限字段（当前主要校验 `net_hosts` 域名格式）。
    fn validate(&self) -> PluginResult<()> {
        for host in &self.net_hosts {
            validate_hostname(host)?;
        }
        Ok(())
    }
}

/// 校验单个域名白名单项：必须是无协议、无端口、无路径的裸主机名。
fn validate_hostname(host: &str) -> PluginResult<()> {
    let host = host.trim();
    if host.is_empty() {
        return Err(PluginError::Manifest("net_hosts 不能包含空域名".to_owned()));
    }
    if host.contains("://")
        || host.contains('/')
        || host.contains(':')
        || host.contains('@')
        || host.chars().any(char::is_whitespace)
    {
        return Err(PluginError::Manifest(format!(
            "net_hosts 项 `{host}` 非法：只能是裸主机名（如 api.example.com）"
        )));
    }
    Ok(())
}

/// 插件贡献的扩展点（`[contributions]` 段），默认全部为空。
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct Contributions {
    /// 右键动作，以动作 ID 为键。
    #[serde(default)]
    pub actions: BTreeMap<String, ActionContribution>,
    /// 文件预览扩展点。
    #[serde(default)]
    pub preview: Option<PreviewContribution>,
    /// 自定义列。
    #[serde(default)]
    pub columns: Vec<ColumnContribution>,
    /// 文件状态徽章。
    #[serde(default)]
    pub badges: Vec<BadgeContribution>,
    /// 属性卡片元数据扩展点。
    #[serde(default)]
    pub properties: Option<PropertiesContribution>,
    /// 搜索 / 命令面板扩展点。
    #[serde(default)]
    pub search: Option<SearchContribution>,
    /// 目录过滤器（芯片）扩展点。
    #[serde(default)]
    pub filters: Vec<FilterContribution>,
    /// 内容搜索文本抽取器扩展点。
    #[serde(default)]
    pub text_extractors: Vec<TextExtractorContribution>,
    /// 侧边面板。
    #[serde(default)]
    pub ui: Vec<UiContribution>,
    /// 生命周期钩子事件名。
    #[serde(default)]
    pub hooks: Vec<String>,
}

impl Contributions {
    /// 校验贡献点的静态 schema（表单字段、选项与范围约束）。
    #[allow(
        clippy::too_many_lines,
        reason = "contribution validation walks every extension point in declaration order"
    )]
    fn validate(&self) -> PluginResult<()> {
        for (action_id, action) in &self.actions {
            if action_id.trim().is_empty() {
                return Err(PluginError::Manifest("动作 ID 不能为空".to_owned()));
            }
            if action.label.trim().is_empty() {
                return Err(PluginError::Manifest(format!(
                    "动作 `{action_id}` 缺少 label"
                )));
            }
            if let (Some(min), Some(max)) = (action.min_selection, action.max_selection)
                && min > max
            {
                return Err(PluginError::Manifest(format!(
                    "动作 `{action_id}` 的 min_selection 大于 max_selection"
                )));
            }
            let mut seen = std::collections::BTreeSet::new();
            for field in &action.form {
                validate_form_field(action_id, field, &mut seen)?;
            }
        }
        if let Some(preview) = &self.preview {
            if preview.label.trim().is_empty() {
                return Err(PluginError::Manifest("preview 缺少 label".to_owned()));
            }
            if preview.extensions.is_empty() {
                return Err(PluginError::Manifest(
                    "preview 必须声明至少一个 extensions 扩展名".to_owned(),
                ));
            }
        }
        // 列与徽章共用 `evaluate-cells` 的 ID 命名空间，ID 必须全局唯一。
        let mut seen = std::collections::BTreeSet::new();
        for column in &self.columns {
            validate_contribution_id("列", &column.id, &mut seen)?;
            if column.label.trim().is_empty() {
                return Err(PluginError::Manifest(format!(
                    "列 `{}` 缺少 label",
                    column.id
                )));
            }
            if let Some(width) = column.default_width
                && !(MIN_COLUMN_WIDTH..=MAX_COLUMN_WIDTH).contains(&width)
            {
                return Err(PluginError::Manifest(format!(
                    "列 `{}` 的 default_width {width} 不在 {MIN_COLUMN_WIDTH}..={MAX_COLUMN_WIDTH} 范围内",
                    column.id
                )));
            }
            validate_extensions("列", &column.id, &column.extensions)?;
        }
        for badge in &self.badges {
            validate_contribution_id("徽章", &badge.id, &mut seen)?;
            validate_extensions("徽章", &badge.id, &badge.extensions)?;
        }
        if let Some(properties) = &self.properties {
            validate_extensions("properties", "properties", &properties.extensions)?;
        }
        if let Some(search) = &self.search {
            validate_search(search)?;
        }
        let mut seen_filters = std::collections::BTreeSet::new();
        for filter in &self.filters {
            validate_contribution_id("过滤器", &filter.id, &mut seen_filters)?;
            if filter.label.trim().is_empty() {
                return Err(PluginError::Manifest(format!(
                    "过滤器 `{}` 缺少 label",
                    filter.id
                )));
            }
            validate_extensions("过滤器", &filter.id, &filter.extensions)?;
        }
        let mut seen_extractors = std::collections::BTreeSet::new();
        for extractor in &self.text_extractors {
            validate_contribution_id("文本抽取器", &extractor.id, &mut seen_extractors)?;
            if extractor.label.trim().is_empty() {
                return Err(PluginError::Manifest(format!(
                    "文本抽取器 `{}` 缺少 label",
                    extractor.id
                )));
            }
            if extractor.extensions.is_empty() {
                return Err(PluginError::Manifest(format!(
                    "文本抽取器 `{}` 必须声明至少一个 extensions 扩展名",
                    extractor.id
                )));
            }
            validate_extensions("文本抽取器", &extractor.id, &extractor.extensions)?;
        }
        // 侧边面板：ID 唯一、标题非空、图标大小上限与安全清洗。
        let mut seen_ui = std::collections::BTreeSet::new();
        for ui in &self.ui {
            validate_contribution_id("侧边面板", &ui.id, &mut seen_ui)?;
            if ui.title.trim().is_empty() {
                return Err(PluginError::Manifest(format!(
                    "侧边面板 `{}` 缺少 title",
                    ui.id
                )));
            }
            if ui.title.chars().count() > 128 {
                return Err(PluginError::Manifest(format!(
                    "侧边面板 `{}` 的 title 超过 128 字符上限",
                    ui.id
                )));
            }
            if let Some(icon) = &ui.icon {
                if icon.len() > crate::ui::MAX_ICON_BYTES {
                    return Err(PluginError::Manifest(format!(
                        "侧边面板 `{}` 的 icon 共 {} 字节，超过上限 {}",
                        ui.id,
                        icon.len(),
                        crate::ui::MAX_ICON_BYTES
                    )));
                }
                if crate::ui::sanitize_icon(icon).is_none() {
                    return Err(PluginError::Manifest(format!(
                        "侧边面板 `{}` 的 icon 不在白名单或含不安全内容",
                        ui.id
                    )));
                }
            }
        }
        // 生命周期钩子：事件名必须在白名单内且不重复。
        let mut seen_hooks = std::collections::BTreeSet::new();
        for event in &self.hooks {
            if !HOOK_EVENTS.contains(&event.as_str()) {
                return Err(PluginError::Manifest(format!(
                    "钩子事件 `{event}` 不在白名单内（可选：{}）",
                    HOOK_EVENTS.join(" / ")
                )));
            }
            if !seen_hooks.insert(event.as_str()) {
                return Err(PluginError::Manifest(format!(
                    "钩子事件 `{event}` 重复声明"
                )));
            }
        }
        Ok(())
    }
}

/// 校验搜索贡献：提供者与命令的 ID 非空且各自唯一，前缀与扩展名合法。
fn validate_search(search: &SearchContribution) -> PluginResult<()> {
    let mut providers = std::collections::BTreeSet::new();
    for provider in &search.providers {
        validate_contribution_id("搜索提供者", &provider.id, &mut providers)?;
        if provider.label.trim().is_empty() {
            return Err(PluginError::Manifest(format!(
                "搜索提供者 `{}` 缺少 label",
                provider.id
            )));
        }
        if let Some(prefix) = &provider.prefix {
            let prefix = prefix.trim();
            if prefix.is_empty()
                || prefix.len() > 32
                || prefix.chars().any(char::is_whitespace)
            {
                return Err(PluginError::Manifest(format!(
                    "搜索提供者 `{}` 的 prefix `{prefix}` 非法：需非空、不超过 32 字节且不含空白",
                    provider.id
                )));
            }
        }
        validate_extensions("搜索提供者", &provider.id, &provider.extensions)?;
    }
    let mut commands = std::collections::BTreeSet::new();
    for command in &search.commands {
        let id = command.id().trim();
        if id.is_empty() {
            return Err(PluginError::Manifest("插件命令 ID 不能为空".to_owned()));
        }
        if !commands.insert(id.to_owned()) {
            return Err(PluginError::Manifest(format!("插件命令 ID `{id}` 重复")));
        }
    }
    Ok(())
}

/// 提供一个默认为 `true` 的布尔值，用于清单字段缺省语义。
const fn default_true() -> bool {
    true
}

/// 自定义列默认宽度下限（像素）。
const MIN_COLUMN_WIDTH: u16 = 48;
/// 自定义列默认宽度上限（像素）。
const MAX_COLUMN_WIDTH: u16 = 1200;

/// 校验贡献点 ID 非空且在列/徽章命名空间内唯一。
fn validate_contribution_id(
    kind: &str,
    id: &str,
    seen: &mut std::collections::BTreeSet<String>,
) -> PluginResult<()> {
    let id = id.trim();
    if id.is_empty() {
        return Err(PluginError::Manifest(format!("{kind} ID 不能为空")));
    }
    if !seen.insert(id.to_owned()) {
        return Err(PluginError::Manifest(format!(
            "{kind} ID `{id}` 重复（列与徽章共用 ID 命名空间）"
        )));
    }
    Ok(())
}

/// 校验扩展名白名单项：非空、无路径分隔符与空白、不含点前缀（允许带点，匹配时归一化）。
fn validate_extensions(kind: &str, id: &str, extensions: &[String]) -> PluginResult<()> {
    for ext in extensions {
        let trimmed = ext.trim().trim_start_matches('.');
        if trimmed.is_empty()
            || trimmed.len() > 32
            || trimmed.contains(['/', '\\', '*'])
            || trimmed.chars().any(char::is_whitespace)
        {
            return Err(PluginError::Manifest(format!(
                "{kind} `{id}` 的扩展名 `{ext}` 非法"
            )));
        }
    }
    Ok(())
}

/// 校验单个表单字段 schema。
fn validate_form_field(
    action_id: &str,
    field: &FormField,
    seen: &mut std::collections::BTreeSet<String>,
) -> PluginResult<()> {
    let id = field.id.trim();
    if id.is_empty() || field.label.trim().is_empty() {
        return Err(PluginError::Manifest(format!(
            "动作 `{action_id}` 的表单字段缺少 id 或 label"
        )));
    }
    if !seen.insert(id.to_owned()) {
        return Err(PluginError::Manifest(format!(
            "动作 `{action_id}` 的表单字段 `{id}` 重复"
        )));
    }
    match field.kind {
        FormKind::Radio | FormKind::Select => {
            if field.options.is_empty() {
                return Err(PluginError::Manifest(format!(
                    "动作 `{action_id}` 的表单字段 `{id}` 缺少 options"
                )));
            }
        }
        FormKind::Number | FormKind::Range => {
            if let (Some(min), Some(max)) = (field.min, field.max)
                && min > max
            {
                return Err(PluginError::Manifest(format!(
                    "动作 `{action_id}` 的表单字段 `{id}` 的 min 大于 max"
                )));
            }
        }
        FormKind::Checkbox | FormKind::Text => {}
    }
    Ok(())
}

/// 单个右键动作贡献。
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ActionContribution {
    /// 动作显示名（菜单项文案）。
    pub label: String,
    /// 一句话说明（可空）。
    #[serde(default)]
    pub description: String,
    /// 子菜单分组名：`Some` 时归入同名子菜单。
    #[serde(default)]
    pub group: Option<String>,
    /// 允许的扩展名白名单（小写、不含点）；空表示不限扩展名。
    #[serde(default)]
    pub extensions: Vec<String>,
    /// 适用的选中对象类型。
    #[serde(default)]
    pub target: ActionTarget,
    /// 最少选中数量。
    #[serde(default)]
    pub min_selection: Option<usize>,
    /// 最多选中数量。
    #[serde(default)]
    pub max_selection: Option<usize>,
    /// 声明式参数表单字段；空表示无参数、点击即执行。
    #[serde(default)]
    pub form: Vec<FormField>,
}

/// 动作适用的选中对象类型。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionTarget {
    /// 仅文件。
    Files,
    /// 仅文件夹。
    Folders,
    /// 文件或文件夹（可混合）。
    #[default]
    Both,
}

/// 声明式参数表单字段类型。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FormKind {
    /// 单选档位。
    #[default]
    Radio,
    /// 下拉框。
    Select,
    /// 数字输入。
    Number,
    /// 滑块。
    Range,
    /// 开关。
    Checkbox,
    /// 文本输入。
    Text,
}

/// 单选 / 下拉的一个选项。
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct FormOption {
    /// 提交给插件的值。
    pub value: String,
    /// 展示名（缺省用 value）。
    #[serde(default)]
    pub label: String,
}

/// 一个声明式参数表单字段（与 WIT `form-field` 同构）。
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct FormField {
    /// 字段 ID（提交 `form-values` 时的键）。
    pub id: String,
    /// 展示名。
    pub label: String,
    /// 控件类型。
    #[serde(default)]
    pub kind: FormKind,
    /// 是否必填。
    #[serde(default)]
    pub required: bool,
    /// 默认值。
    #[serde(default)]
    pub default: Option<String>,
    /// Radio / Select 的选项。
    #[serde(default)]
    pub options: Vec<FormOption>,
    /// 数值下限（Number / Range）。
    #[serde(default)]
    pub min: Option<f64>,
    /// 数值上限（Number / Range）。
    #[serde(default)]
    pub max: Option<f64>,
    /// 步进（Range）。
    #[serde(default)]
    pub step: Option<f64>,
    /// 字段说明（可空）。
    #[serde(default)]
    pub description: String,
}

/// 文件预览贡献。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct PreviewContribution {
    /// 预览显示名。
    pub label: String,
    /// 匹配的扩展名白名单（小写、不含点）。
    #[serde(default)]
    pub extensions: Vec<String>,
    /// 与原生预览的优先级关系。
    #[serde(default)]
    pub priority: PreviewPriority,
}

/// 插件预览相对原生预览的优先级。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreviewPriority {
    /// 默认：不抢占原生预览，只在原生无可用预览时兜底。
    #[default]
    Fallback,
    /// 允许覆盖原生预览（由用户在插件设置中显式开启）。
    Override,
}

/// 单个自定义列贡献。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ColumnContribution {
    /// 列标识。
    pub id: String,
    /// 列显示名。
    pub label: String,
    /// 列默认宽度（像素）；缺省由宿主按内容决定。
    #[serde(default)]
    pub default_width: Option<u16>,
    /// 单元格内容对齐方式。
    #[serde(default)]
    pub align: ColumnAlign,
    /// 排序值类型（详情视图点击列头排序时使用）。
    #[serde(default)]
    pub sort: ColumnSort,
    /// 适用的扩展名白名单（小写、不含点）；空表示不限扩展名。
    #[serde(default)]
    pub extensions: Vec<String>,
    /// 适用的条目类型。
    #[serde(default)]
    pub target: ActionTarget,
}

/// 自定义列内容对齐方式。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColumnAlign {
    /// 左对齐（默认）。
    #[default]
    Left,
    /// 右对齐。
    Right,
}

/// 自定义列排序值类型。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColumnSort {
    /// 文本（自然序，忽略大小写，默认）。
    #[default]
    Text,
    /// 数值（按 `f64` 解析，无法解析的排在已求值项之后）。
    Number,
    /// 时间戳（Unix 秒）。
    Timestamp,
}

/// 单个文件状态徽章贡献。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct BadgeContribution {
    /// 徽章标识（在 `evaluate-cells` 中作为列 ID 传入）。
    pub id: String,
    /// 徽章展示名（用于设置/菜单，可空）。
    #[serde(default)]
    pub label: String,
    /// 适用的扩展名白名单；空表示不限扩展名。
    #[serde(default)]
    pub extensions: Vec<String>,
    /// 适用的条目类型。
    #[serde(default)]
    pub target: ActionTarget,
}

/// 属性卡片元数据贡献。
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct PropertiesContribution {
    /// 分组标题（可空，缺省使用插件名）。
    #[serde(default)]
    pub label: String,
    /// 适用的扩展名白名单；空表示不限扩展名。
    #[serde(default)]
    pub extensions: Vec<String>,
    /// 适用的条目类型。
    #[serde(default)]
    pub target: ActionTarget,
}

/// 搜索 / 命令面板贡献。
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct SearchContribution {
    /// 插件提供的命令列表（支持旧的纯字符串 ID 与结构化声明两种写法）。
    #[serde(default)]
    pub commands: Vec<CommandContribution>,
    /// 结构化搜索提供者列表。
    #[serde(default)]
    pub providers: Vec<SearchProviderContribution>,
}

/// 命令面板贡献：兼容旧式 `"cmd-id"` 字符串与结构化表两种形式。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum CommandContribution {
    /// 结构化命令声明（`id`、`label`/`title`、`description`、`changes_files`）。
    Detailed(CommandDetails),
    /// 旧式纯命令 ID 字符串。
    Id(String),
}

/// 结构化插件命令声明。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct CommandDetails {
    /// 命令 ID（在插件内唯一）。
    pub id: String,
    /// 命令显示名（也可写作 `title`；缺省回退到命令 ID）。
    #[serde(default, alias = "title")]
    pub label: String,
    /// 简介，缺省为空。
    #[serde(default)]
    pub description: String,
    /// 是否修改文件系统；为 `true` 时不进入集成 API 的安全清单。
    #[serde(default)]
    pub changes_files: bool,
}

impl CommandContribution {
    /// 命令 ID。
    #[must_use]
    pub const fn id(&self) -> &str {
        match self {
            Self::Detailed(details) => details.id.as_str(),
            Self::Id(id) => id.as_str(),
        }
    }

    /// 显示名；未填写时回退到命令 ID。
    #[must_use]
    pub fn label(&self) -> &str {
        match self {
            Self::Detailed(details) if !details.label.trim().is_empty() => {
                details.label.as_str()
            }
            Self::Detailed(details) => details.id.as_str(),
            Self::Id(id) => id.as_str(),
        }
    }

    /// 简介；旧式写法为空。
    #[must_use]
    pub const fn description(&self) -> &str {
        match self {
            Self::Detailed(details) => details.description.as_str(),
            Self::Id(_) => "",
        }
    }

    /// 是否修改文件系统。
    #[must_use]
    pub const fn changes_files(&self) -> bool {
        match self {
            Self::Detailed(details) => details.changes_files,
            Self::Id(_) => false,
        }
    }
}

/// 单个结构化搜索提供者。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct SearchProviderContribution {
    /// 提供者 ID（传给宿主动态查询的 scope）。
    pub id: String,
    /// 展示名（也可写作 `title`）。
    #[serde(alias = "title")]
    pub label: String,
    /// 触发前缀（如 `demo:`）；输入以此开头时路由到该提供者。
    #[serde(default)]
    pub prefix: Option<String>,
    /// 是否参与全局混合搜索；缺省为 `true`。
    #[serde(default = "default_true")]
    pub global: bool,
    /// 结果（本地路径命中）适用的扩展名白名单；空表示不限。
    #[serde(default)]
    pub extensions: Vec<String>,
}

/// 单个目录过滤器贡献（以芯片形式出现在目录过滤 UI）。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct FilterContribution {
    /// 过滤器 ID（插件内唯一）。
    pub id: String,
    /// 芯片显示名（也可写作 `title`）。
    #[serde(alias = "title")]
    pub label: String,
    /// 说明，缺省为空。
    #[serde(default)]
    pub description: String,
    /// 适用的扩展名白名单；空表示不限。
    #[serde(default)]
    pub extensions: Vec<String>,
    /// 适用的条目类型。
    #[serde(default)]
    pub target: ActionTarget,
}

/// 单个内容搜索文本抽取器贡献。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct TextExtractorContribution {
    /// 抽取器 ID（插件内唯一）。
    pub id: String,
    /// 展示名（也可写作 `title`）。
    #[serde(alias = "title")]
    pub label: String,
    /// 适用的扩展名白名单（必须非空）。
    pub extensions: Vec<String>,
}

/// 单个侧边面板贡献。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct UiContribution {
    /// 面板标识。
    pub id: String,
    /// 面板标题。
    pub title: String,
    /// 面板图标：受限图标名白名单（如 `info`、`list`）或安全清洗后的内联 SVG 文本。
    #[serde(default)]
    pub icon: Option<String>,
    /// 停靠区域（`left` / `right`，缺省停靠右侧辅助面板区）.
    #[serde(default)]
    pub dock: crate::ui::Dock,
    /// 同区域入口的排序权重（越小越靠前，缺省为 0）。
    #[serde(default)]
    pub order: i32,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_toml() -> String {
        r#"
[plugin]
id = "com.arke.sample"
name = "Sample"
version = "0.1.0"
api_version = "1"

[permissions]
storage = true
net_hosts = ["api.example.com"]
"#
        .to_owned()
    }

    #[test]
    fn parses_valid_manifest() -> PluginResult<()> {
        let manifest = Manifest::from_toml_str(&valid_toml())?;
        assert_eq!(manifest.plugin.id, "com.arke.sample");
        assert!(manifest.permissions.storage);
        assert_eq!(manifest.permissions.net_hosts, vec!["api.example.com"]);
        assert!(manifest.contributions.actions.is_empty());
        Ok(())
    }

    #[test]
    fn rejects_missing_api_version_field() {
        let toml = r#"
[plugin]
id = "com.arke.sample"
name = "Sample"
version = "0.1.0"
"#;
        assert!(matches!(
            Manifest::from_toml_str(toml),
            Err(PluginError::Manifest(_))
        ));
    }

    #[test]
    fn rejects_non_reverse_dns_id() {
        let toml = valid_toml().replace("com.arke.sample", "UPPER_CASE");
        assert!(matches!(
            Manifest::from_toml_str(&toml),
            Err(PluginError::InvalidId(_))
        ));
    }

    #[test]
    fn rejects_id_without_dot() {
        let toml = valid_toml().replace("com.arke.sample", "sample");
        assert!(matches!(
            Manifest::from_toml_str(&toml),
            Err(PluginError::InvalidId(_))
        ));
    }

    #[test]
    fn rejects_id_with_invalid_shape() {
        let leading = valid_toml().replace("com.arke.sample", "-bad.id");
        assert!(matches!(
            Manifest::from_toml_str(&leading),
            Err(PluginError::InvalidId(_))
        ));
        let overlong = format!("com.{}", "a".repeat(61));
        let toml = valid_toml().replace("com.arke.sample", &overlong);
        assert!(matches!(
            Manifest::from_toml_str(&toml),
            Err(PluginError::InvalidId(_))
        ));
    }

    #[test]
    fn rejects_invalid_semver() {
        let toml = valid_toml().replace("0.1.0", "not-a-version");
        assert!(matches!(
            Manifest::from_toml_str(&toml),
            Err(PluginError::Version(_))
        ));
    }

    #[test]
    fn rejects_unsupported_api_version() {
        let toml = valid_toml().replace("\"1\"", "\"2\"");
        assert!(matches!(
            Manifest::from_toml_str(&toml),
            Err(PluginError::Version(_))
        ));
    }

    #[test]
    fn rejects_net_host_with_scheme() {
        let toml = valid_toml().replace("api.example.com", "https://api.example.com");
        assert!(matches!(
            Manifest::from_toml_str(&toml),
            Err(PluginError::Manifest(_))
        ));
    }

    #[test]
    fn rejects_net_host_with_path() {
        let toml = valid_toml().replace("api.example.com", "api.example.com/v1");
        assert!(matches!(
            Manifest::from_toml_str(&toml),
            Err(PluginError::Manifest(_))
        ));
    }

    #[test]
    fn detects_prerelease_version() -> PluginResult<()> {
        let toml = valid_toml().replace("0.1.0", "0.2.0-beta.1");
        let manifest = Manifest::from_toml_str(&toml)?;
        assert!(manifest.is_prerelease());
        Ok(())
    }

    #[test]
    fn permissions_default_to_deny_all() -> PluginResult<()> {
        let toml = r#"
[plugin]
id = "com.arke.sample"
name = "Sample"
version = "0.1.0"
api_version = "1"
"#;
        let manifest = Manifest::from_toml_str(toml)?;
        let p = &manifest.permissions;
        assert!(!p.fs_read_selected);
        assert!(!p.fs_write_selected);
        assert!(!p.clipboard);
        assert!(!p.notify);
        assert!(!p.storage);
        assert!(!p.high_memory);
        assert!(p.net_hosts.is_empty());
        Ok(())
    }

    #[test]
    fn rejects_unknown_permission_field() {
        let toml = r#"
[plugin]
id = "com.arke.sample"
name = "Sample"
version = "0.1.0"
api_version = "1"

[permissions]
full_disk_access = true
"#;
        assert!(matches!(
            Manifest::from_toml_str(toml),
            Err(PluginError::Manifest(_))
        ));
    }

    /// 旧清单只写 columns 的 id/label 时，新字段全部走默认值。
    #[test]
    fn legacy_column_manifest_stays_compatible() -> PluginResult<()> {
        let toml = format!(
            "{}\n[[contributions.columns]]\nid = \"hash\"\nlabel = \"Hash\"\n",
            valid_toml()
        );
        let manifest = Manifest::from_toml_str(&toml)?;
        let col = &manifest.contributions.columns[0];
        assert_eq!(col.id, "hash");
        assert_eq!(col.default_width, None);
        assert_eq!(col.align, ColumnAlign::Left);
        assert_eq!(col.sort, ColumnSort::Text);
        assert!(col.extensions.is_empty());
        assert_eq!(col.target, ActionTarget::Both);
        assert!(manifest.contributions.badges.is_empty());
        assert!(manifest.contributions.properties.is_none());
        Ok(())
    }

    /// 解析扩展列、徽章与属性元数据贡献点。
    #[test]
    fn parses_column_badge_properties_contributions() -> PluginResult<()> {
        let toml = format!(
            r#"{}
[[contributions.columns]]
id = "size_kb"
label = "Size (KB)"
default_width = 120
align = "right"
sort = "number"
extensions = [".dwg", "DXF"]
target = "files"

[[contributions.badges]]
id = "checked"
label = "Checked"
extensions = ["dwg"]
target = "files"

[contributions.properties]
label = "Drawing Info"
extensions = ["dwg"]
target = "files"
"#,
            valid_toml()
        );
        let manifest = Manifest::from_toml_str(&toml)?;
        let col = &manifest.contributions.columns[0];
        assert_eq!(col.default_width, Some(120));
        assert_eq!(col.align, ColumnAlign::Right);
        assert_eq!(col.sort, ColumnSort::Number);
        assert_eq!(col.extensions, vec![".dwg", "DXF"]);
        assert_eq!(col.target, ActionTarget::Files);
        assert_eq!(manifest.contributions.badges[0].id, "checked");
        assert_eq!(manifest.contributions.badges[0].target, ActionTarget::Files);
        let props = manifest.contributions.properties.as_ref();
        assert!(props.is_some_and(|p| p.label == "Drawing Info"));
        Ok(())
    }

    /// 静态校验：空 ID、重复 ID、非法的宽度与扩展名都要拒绝。
    #[test]
    fn rejects_invalid_column_badge_and_property_declarations() {
        let column = |extra: &str| {
            format!(
                "{}\n[[contributions.columns]]\nid = \"col\"\nlabel = \"Col\"\n{extra}",
                valid_toml()
            )
        };
        // 宽度越界。
        assert!(matches!(
            Manifest::from_toml_str(&column("default_width = 10")),
            Err(PluginError::Manifest(_))
        ));
        assert!(matches!(
            Manifest::from_toml_str(&column("default_width = 5000")),
            Err(PluginError::Manifest(_))
        ));
        // 非法扩展名。
        assert!(matches!(
            Manifest::from_toml_str(&column("extensions = [\"a/b\"]")),
            Err(PluginError::Manifest(_))
        ));
        assert!(matches!(
            Manifest::from_toml_str(&column("extensions = [\"\"]")),
            Err(PluginError::Manifest(_))
        ));
        // 空 label。
        let empty_label = format!(
            "{}\n[[contributions.columns]]\nid = \"col\"\nlabel = \" \"\n",
            valid_toml()
        );
        assert!(matches!(
            Manifest::from_toml_str(&empty_label),
            Err(PluginError::Manifest(_))
        ));
        // 重复列 ID。
        let dup = format!(
            "{}\n[[contributions.columns]]\nid = \"col\"\nlabel = \"A\"\n\
             [[contributions.columns]]\nid = \"col\"\nlabel = \"B\"\n",
            valid_toml()
        );
        assert!(matches!(
            Manifest::from_toml_str(&dup),
            Err(PluginError::Manifest(_))
        ));
        // 列与徽章共用 ID 命名空间，冲突拒绝。
        let clash = format!(
            "{}\n[[contributions.columns]]\nid = \"x\"\nlabel = \"X\"\n\
             [[contributions.badges]]\nid = \"x\"\n",
            valid_toml()
        );
        assert!(matches!(
            Manifest::from_toml_str(&clash),
            Err(PluginError::Manifest(_))
        ));
        // 属性贡献点扩展名非法。
        let bad_props = format!(
            "{}\n[contributions.properties]\nextensions = [\"a b\"]\n",
            valid_toml()
        );
        assert!(matches!(
            Manifest::from_toml_str(&bad_props),
            Err(PluginError::Manifest(_))
        ));
    }

    /// 旧式 `search.commands = ["id"]` 仍可解析，且新字段缺省为空。
    #[test]
    fn legacy_search_commands_stay_compatible() -> PluginResult<()> {
        let toml = format!(
            "{}\n[contributions.search]\ncommands = [\"run\"]\n",
            valid_toml()
        );
        let manifest = Manifest::from_toml_str(&toml)?;
        let search = manifest
            .contributions
            .search
            .as_ref()
            .ok_or_else(|| PluginError::State("missing search".to_owned()))?;
        assert_eq!(search.commands.len(), 1);
        assert_eq!(search.commands[0].id(), "run");
        assert_eq!(search.commands[0].label(), "run");
        assert!(!search.commands[0].changes_files());
        assert!(search.providers.is_empty());
        assert!(manifest.contributions.filters.is_empty());
        assert!(manifest.contributions.text_extractors.is_empty());
        Ok(())
    }

    /// 结构化搜索提供者、命令、过滤器与文本抽取器解析与字段别名。
    #[test]
    fn parses_structured_search_commands_filters_and_extractors() -> PluginResult<()> {
        let toml = format!(
            r#"{}
[[contributions.search.providers]]
id = "demo"
title = "Demo Search"
prefix = "demo:"
global = false
extensions = ["txt"]

[[contributions.search.commands]]
id = "format"
title = "Format Text"
description = "Formats the selection"
changes_files = true

[[contributions.search.commands]]
id = "legacy"

[[contributions.filters]]
id = "big"
label = "Big Files"
description = "Only big files"
extensions = ["log"]
target = "files"

[[contributions.text_extractors]]
id = "cadx"
title = "CADX Text"
extensions = [".cadx", "CADX"]
"#,
            valid_toml()
        );
        let manifest = Manifest::from_toml_str(&toml)?;
        let search = manifest
            .contributions
            .search
            .as_ref()
            .ok_or_else(|| PluginError::State("missing search".to_owned()))?;
        let provider = &search.providers[0];
        assert_eq!(provider.id, "demo");
        assert_eq!(provider.label, "Demo Search");
        assert_eq!(provider.prefix.as_deref(), Some("demo:"));
        assert!(!provider.global);
        assert_eq!(provider.extensions, vec!["txt"]);
        assert_eq!(search.commands.len(), 2);
        assert_eq!(search.commands[0].id(), "format");
        assert_eq!(search.commands[0].label(), "Format Text");
        assert_eq!(search.commands[0].description(), "Formats the selection");
        assert!(search.commands[0].changes_files());
        assert_eq!(search.commands[1].id(), "legacy");
        assert!(!search.commands[1].changes_files());
        let filter = &manifest.contributions.filters[0];
        assert_eq!(filter.label, "Big Files");
        assert_eq!(filter.target, ActionTarget::Files);
        assert_eq!(filter.extensions, vec!["log"]);
        let extractor = &manifest.contributions.text_extractors[0];
        assert_eq!(extractor.label, "CADX Text");
        assert_eq!(extractor.extensions, vec![".cadx", "CADX"]);
        Ok(())
    }

    /// 新贡献点的静态校验：空/重复 ID、非法前缀与空抽取器扩展名都拒绝。
    #[test]
    fn rejects_invalid_search_filter_and_extractor_declarations() {
        let with = |extra: &str| format!("{}\n{extra}", valid_toml());
        // 提供者前缀含空白。
        assert!(matches!(
            Manifest::from_toml_str(&with(
                "[[contributions.search.providers]]\nid = \"p\"\nlabel = \"P\"\nprefix = \"a b\"\n"
            )),
            Err(PluginError::Manifest(_))
        ));
        // 提供者 ID 重复。
        assert!(matches!(
            Manifest::from_toml_str(&with(
                "[[contributions.search.providers]]\nid = \"p\"\nlabel = \"P\"\n\
                 [[contributions.search.providers]]\nid = \"p\"\nlabel = \"Q\"\n"
            )),
            Err(PluginError::Manifest(_))
        ));
        // 结构化命令缺 ID。
        assert!(matches!(
            Manifest::from_toml_str(&with(
                "[[contributions.search.commands]]\nid = \"\"\nlabel = \"C\"\n"
            )),
            Err(PluginError::Manifest(_))
        ));
        // 命令 ID 重复（结构化与旧式混用）。
        assert!(matches!(
            Manifest::from_toml_str(&with(
                "[contributions.search]\ncommands = [\"c\"]\n\
                 [[contributions.search.commands]]\nid = \"c\"\nlabel = \"C\"\n"
            )),
            Err(PluginError::Manifest(_))
        ));
        // 过滤器缺 label。
        assert!(matches!(
            Manifest::from_toml_str(&with(
                "[[contributions.filters]]\nid = \"f\"\nlabel = \"\"\n"
            )),
            Err(PluginError::Manifest(_))
        ));
        // 文本抽取器必须声明扩展名。
        assert!(matches!(
            Manifest::from_toml_str(&with(
                "[[contributions.text_extractors]]\nid = \"x\"\nlabel = \"X\"\n"
            )),
            Err(PluginError::Manifest(_))
        ));
    }

    /// 钩子贡献点：事件名必须在白名单内、不可重复，且必须开启 `permissions.hooks`。
    #[test]
    fn hooks_declarations_are_validated_against_whitelist_and_permission() {
        let toml = |perms: &str, hooks: &str| {
            format!(
                "[plugin]\nid = \"com.arke.hook\"\nname = \"Hook\"\nversion = \"1.0.0\"\napi_version = \"1\"\n\
                 {perms}\n[contributions]\nhooks = {hooks}\n"
            )
        };
        let ok = Manifest::from_toml_str(&toml(
            "[permissions]\nhooks = true",
            "[\"on_startup\", \"on_files_copied\"]",
        ))
        .expect("valid hooks manifest");
        assert_eq!(ok.contributions.hooks.len(), 2);
        assert!(ok.permissions.hooks);
        assert!(!ok.is_data_only());
        // 未开启权限却被声明：校验失败。
        assert!(matches!(
            Manifest::from_toml_str(&toml("", "[\"on_startup\"]")),
            Err(PluginError::Manifest(_))
        ));
        // 非白名单事件。
        assert!(matches!(
            Manifest::from_toml_str(&toml(
                "[permissions]\nhooks = true",
                "[\"on_launch\"]"
            )),
            Err(PluginError::Manifest(_))
        ));
        // 重复事件。
        assert!(matches!(
            Manifest::from_toml_str(&toml(
                "[permissions]\nhooks = true",
                "[\"on_startup\", \"on_startup\"]"
            )),
            Err(PluginError::Manifest(_))
        ));
    }

    /// 纯数据插件类型：缺省为逻辑插件，`theme` / `icon-pack` 解析并标记为免 wasm。
    #[test]
    fn plugin_kind_defaults_to_logic_and_parses_data_only_kinds() {
        let base = "[plugin]\nid = \"com.arke.theme\"\nname = \"T\"\nversion = \"1.0.0\"\napi_version = \"1\"\n";
        let logic = Manifest::from_toml_str(base).expect("logic");
        assert_eq!(logic.kind(), PluginKind::Logic);
        assert!(!logic.is_data_only());
        let theme = Manifest::from_toml_str(&format!("{base}kind = \"theme\"\n")).expect("theme");
        assert_eq!(theme.kind(), PluginKind::Theme);
        assert!(theme.is_data_only());
        let pack =
            Manifest::from_toml_str(&format!("{base}kind = \"icon-pack\"\n")).expect("icon-pack");
        assert_eq!(pack.kind(), PluginKind::IconPack);
        assert!(pack.is_data_only());
        // 未知类型拒绝。
        assert!(Manifest::from_toml_str(&format!("{base}kind = \"widget\"\n")).is_err());
        // 旧清单（没有 hooks 权限字段）仍可读且默认为 false。
        let old = Manifest::from_toml_str(
            "[plugin]\nid = \"com.arke.old\"\nname = \"Old\"\nversion = \"1.0.0\"\napi_version = \"1\"\n[permissions]\nnotify = true\n",
        )
        .expect("old manifest");
        assert!(!old.permissions.hooks);
    }
}
