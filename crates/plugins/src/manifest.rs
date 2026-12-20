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
        Ok(())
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
    /// 搜索 / 命令面板扩展点。
    #[serde(default)]
    pub search: Option<SearchContribution>,
    /// 侧边面板。
    #[serde(default)]
    pub ui: Vec<UiContribution>,
    /// 生命周期钩子事件名。
    #[serde(default)]
    pub hooks: Vec<String>,
}

impl Contributions {
    /// 校验贡献点的静态 schema（表单字段、选项与范围约束）。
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
        Ok(())
    }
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
}

/// 搜索 / 命令面板贡献。
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct SearchContribution {
    /// 插件提供的命令 ID 列表。
    #[serde(default)]
    pub commands: Vec<String>,
}

/// 单个侧边面板贡献。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct UiContribution {
    /// 面板标识。
    pub id: String,
    /// 面板标题。
    pub title: String,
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
}
