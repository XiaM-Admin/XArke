//! 扩展点匹配与表单校验：纯内存逻辑，不触达 WASM。
//!
//! 右键菜单建菜单时只调用这里的 [`matching_actions`]（读清单规则，零 WASM 调用）；
//! 表单提交时用 [`validate_form`] 做必填与范围校验，归一化成传给 WASM 的字符串对。

use std::path::Path;

use crate::error::{PluginError, PluginResult};
use crate::manifest::{
    ActionContribution, ActionTarget, BadgeContribution, ColumnContribution, FilterContribution,
    FormField, FormKind, Manifest, PreviewContribution, PropertiesContribution,
    SearchProviderContribution, TextExtractorContribution,
};

/// 选中项的匹配视图（由宿主从选中路径构造）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectionItem {
    /// 是否为目录。
    pub is_dir: bool,
    /// 小写扩展名（不含点；目录或无扩展名为 `None`）。
    pub extension: Option<String>,
}

impl SelectionItem {
    /// 从路径推导（不访问文件系统，`is_dir` 由调用方给出）。
    #[must_use]
    pub fn new(is_dir: bool, path: &Path) -> Self {
        Self {
            is_dir,
            extension: extension_of(path),
        }
    }
}

/// 取路径的小写扩展名（不含点；空扩展名返回 `None`）。
#[must_use]
pub fn extension_of(path: &Path) -> Option<String> {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.trim().trim_start_matches('.').to_ascii_lowercase())
        .filter(|e| !e.is_empty())
}

/// 扩展名白名单归一化比较（忽略大小写与前置点）。
fn extension_matches(list: &[String], extension: Option<&str>) -> bool {
    let Some(ext) = extension else {
        return false;
    };
    list.iter().any(|allowed| {
        let allowed = allowed.trim().trim_start_matches('.').to_ascii_lowercase();
        !allowed.is_empty() && allowed == ext
    })
}

/// 动作是否匹配当前选中：对象类型、扩展名白名单与数量范围。
#[must_use]
pub fn action_matches(action: &ActionContribution, selection: &[SelectionItem]) -> bool {
    if selection.is_empty() {
        return false;
    }
    let count = selection.len();
    if action.min_selection.is_some_and(|min| count < min) {
        return false;
    }
    if action.max_selection.is_some_and(|max| count > max) {
        return false;
    }
    let all_files = selection.iter().all(|s| !s.is_dir);
    let all_dirs = selection.iter().all(|s| s.is_dir);
    match action.target {
        ActionTarget::Files if !all_files => return false,
        ActionTarget::Folders if !all_dirs => return false,
        _ => {}
    }
    if !action.extensions.is_empty() {
        return selection
            .iter()
            .all(|s| !s.is_dir && extension_matches(&action.extensions, s.extension.as_deref()));
    }
    true
}

/// 清单中匹配当前选中的全部动作：`(动作 ID, 动作)`，按动作 ID 排序。
#[must_use]
pub fn matching_actions<'a>(
    manifest: &'a Manifest,
    selection: &[SelectionItem],
) -> Vec<(&'a str, &'a ActionContribution)> {
    manifest
        .contributions
        .actions
        .iter()
        .filter(|(_, action)| action_matches(action, selection))
        .map(|(id, action)| (id.as_str(), action))
        .collect()
}

/// 预览贡献是否匹配该扩展名。
#[must_use]
pub fn preview_matches(preview: &PreviewContribution, extension: Option<&str>) -> bool {
    extension_matches(&preview.extensions, extension)
}

/// 对象类型是否满足贡献点的 `target` 约束。
const fn target_matches(target: ActionTarget, is_dir: bool) -> bool {
    match target {
        ActionTarget::Files => !is_dir,
        ActionTarget::Folders => is_dir,
        ActionTarget::Both => true,
    }
}

/// 扩展名白名单是否适用：空列表不限；非空只匹配文件且扩展名在列表内。
fn extension_filter_matches(extensions: &[String], is_dir: bool, extension: Option<&str>) -> bool {
    extensions.is_empty()
        || (!is_dir && extension_matches(extensions, extension))
}

/// 自定义列是否适用于该条目类型与扩展名。
#[must_use]
pub fn column_matches(
    column: &ColumnContribution,
    is_dir: bool,
    extension: Option<&str>,
) -> bool {
    target_matches(column.target, is_dir)
        && extension_filter_matches(&column.extensions, is_dir, extension)
}

/// 徽章是否适用于该条目类型与扩展名。
#[must_use]
pub fn badge_matches(badge: &BadgeContribution, is_dir: bool, extension: Option<&str>) -> bool {
    target_matches(badge.target, is_dir)
        && extension_filter_matches(&badge.extensions, is_dir, extension)
}

/// 属性元数据贡献是否适用于该条目类型与扩展名。
#[must_use]
pub fn properties_matches(
    properties: &PropertiesContribution,
    is_dir: bool,
    extension: Option<&str>,
) -> bool {
    target_matches(properties.target, is_dir)
        && extension_filter_matches(&properties.extensions, is_dir, extension)
}

/// 清单中适用于指定条目的全部自定义列，保持声明顺序。
#[must_use]
pub fn matching_columns<'a>(
    manifest: &'a Manifest,
    is_dir: bool,
    extension: Option<&str>,
) -> Vec<&'a ColumnContribution> {
    manifest
        .contributions
        .columns
        .iter()
        .filter(|col| column_matches(col, is_dir, extension))
        .collect()
}

/// 清单中适用于指定条目的全部徽章，保持声明顺序。
#[must_use]
pub fn matching_badges<'a>(
    manifest: &'a Manifest,
    is_dir: bool,
    extension: Option<&str>,
) -> Vec<&'a BadgeContribution> {
    manifest
        .contributions
        .badges
        .iter()
        .filter(|badge| badge_matches(badge, is_dir, extension))
        .collect()
}

/// 搜索提供者的触发前缀是否匹配输入；匹配时返回去掉前缀后的查询文本（前缀比较忽略大小写）。
#[must_use]
pub fn provider_prefix_text<'a>(
    provider: &SearchProviderContribution,
    input: &'a str,
) -> Option<&'a str> {
    let prefix = provider.prefix.as_deref()?.trim();
    if prefix.is_empty() {
        return None;
    }
    if input.len() < prefix.len() || !input.is_char_boundary(prefix.len()) {
        return None;
    }
    let (head, rest) = input.split_at(prefix.len());
    if head.to_lowercase() == prefix.to_lowercase() {
        Some(rest.trim_start())
    } else {
        None
    }
}

/// 过滤器是否适用于该条目类型与扩展名。
#[must_use]
pub fn filter_matches(
    filter: &FilterContribution,
    is_dir: bool,
    extension: Option<&str>,
) -> bool {
    target_matches(filter.target, is_dir)
        && extension_filter_matches(&filter.extensions, is_dir, extension)
}

/// 清单中适用于指定条目的全部过滤器，保持声明顺序。
#[must_use]
pub fn matching_filters<'a>(
    manifest: &'a Manifest,
    is_dir: bool,
    extension: Option<&str>,
) -> Vec<&'a FilterContribution> {
    manifest
        .contributions
        .filters
        .iter()
        .filter(|filter| filter_matches(filter, is_dir, extension))
        .collect()
}

/// 文本抽取器是否匹配该扩展名。
#[must_use]
pub fn text_extractor_matches(
    extractor: &TextExtractorContribution,
    extension: Option<&str>,
) -> bool {
    extension_matches(&extractor.extensions, extension)
}

/// 清单中匹配该扩展名的文本抽取器，保持声明顺序。
#[must_use]
pub fn matching_text_extractors<'a>(
    manifest: &'a Manifest,
    extension: Option<&str>,
) -> Vec<&'a TextExtractorContribution> {
    manifest
        .contributions
        .text_extractors
        .iter()
        .filter(|extractor| text_extractor_matches(extractor, extension))
        .collect()
}

/// 校验用户提交的表单值，归一化为 `(字段 ID, 字符串值)` 对（按字段顺序，传给 WASM）。
///
/// 缺失字段用 `default` 补齐；必填缺失、数值越界、选项不在列表内均返回 [`PluginError::Guest`]。
pub fn validate_form(
    fields: &[FormField],
    submitted: &[(String, String)],
) -> PluginResult<Vec<(String, String)>> {
    let mut out = Vec::with_capacity(fields.len());
    for field in fields {
        let raw = submitted
            .iter()
            .rev()
            .find(|(id, _)| id == &field.id)
            .map(|(_, value)| value.clone())
            .or_else(|| field.default.clone());
        let value = normalize_field(field, raw.as_deref())?;
        out.push((field.id.clone(), value));
    }
    Ok(out)
}

/// 归一化单个字段的原始字符串值。
fn normalize_field(field: &FormField, raw: Option<&str>) -> PluginResult<String> {
    let missing = || PluginError::Guest(format!("表单字段 `{}` 必填", field.id));
    match field.kind {
        FormKind::Checkbox => {
            let checked = match raw.map(str::trim) {
                None | Some("") => None,
                Some(v)
                    if v.eq_ignore_ascii_case("true")
                        || v == "1"
                        || v.eq_ignore_ascii_case("on") =>
                {
                    Some(true)
                }
                Some(v)
                    if v.eq_ignore_ascii_case("false")
                        || v == "0"
                        || v.eq_ignore_ascii_case("off") =>
                {
                    Some(false)
                }
                Some(other) => {
                    return Err(PluginError::Guest(format!(
                        "表单字段 `{}` 的布尔值 `{other}` 非法",
                        field.id
                    )));
                }
            };
            let checked = match checked {
                Some(value) => value,
                None if field.required => return Err(missing()),
                None => false,
            };
            if field.required && !checked {
                return Err(PluginError::Guest(format!(
                    "表单字段 `{}` 必须勾选",
                    field.id
                )));
            }
            Ok(if checked { "true" } else { "false" }.to_owned())
        }
        FormKind::Radio | FormKind::Select => {
            let Some(value) = raw.map(str::trim).filter(|v| !v.is_empty()) else {
                if field.required {
                    return Err(missing());
                }
                return Ok(String::new());
            };
            if !field.options.is_empty() && !field.options.iter().any(|opt| opt.value == value) {
                return Err(PluginError::Guest(format!(
                    "表单字段 `{}` 的取值 `{value}` 不在可选项内",
                    field.id
                )));
            }
            Ok(value.to_owned())
        }
        FormKind::Number | FormKind::Range => {
            let Some(value) = raw.map(str::trim).filter(|v| !v.is_empty()) else {
                if field.required {
                    return Err(missing());
                }
                return Ok(String::new());
            };
            let number: f64 = value.parse().map_err(|_parse| {
                PluginError::Guest(format!(
                    "表单字段 `{}` 需要数字，收到 `{value}`",
                    field.id
                ))
            })?;
            if !number.is_finite() {
                return Err(PluginError::Guest(format!(
                    "表单字段 `{}` 的数值非法",
                    field.id
                )));
            }
            if field.min.is_some_and(|min| number < min)
                || field.max.is_some_and(|max| number > max)
            {
                return Err(PluginError::Guest(format!(
                    "表单字段 `{}` 的数值 `{value}` 超出允许范围",
                    field.id
                )));
            }
            Ok(format!("{number}"))
        }
        FormKind::Text => {
            let value = raw.unwrap_or_default().trim().to_owned();
            if field.required && value.is_empty() {
                return Err(missing());
            }
            Ok(value)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::{FormOption, PreviewPriority};

    fn manifest_toml() -> String {
        r#"
[plugin]
id = "com.arke.sample"
name = "Sample"
version = "0.1.0"
api_version = "1"

[contributions.actions.optimize]
label = "Optimize"
group = "Tools"
extensions = ["xlsx", "XLS"]
target = "files"
min_selection = 1
max_selection = 2

[[contributions.actions.optimize.form]]
id = "level"
label = "Level"
kind = "radio"
required = true
default = "fast"
options = [
  { value = "fast", label = "Fast" },
  { value = "max", label = "Max" },
]

[[contributions.actions.optimize.form]]
id = "count"
label = "Count"
kind = "range"
min = 1.0
max = 10.0
default = "3"

[[contributions.actions.optimize.form]]
id = "backup"
label = "Backup"
kind = "checkbox"
default = "true"

[[contributions.actions.optimize.form]]
id = "note"
label = "Note"
kind = "text"

[contributions.actions.open_dirs]
label = "Open folders"
target = "folders"

[contributions.preview]
label = "Sample preview"
extensions = ["xlsx"]
priority = "override"
"#
        .to_owned()
    }

    fn file(name: &str) -> SelectionItem {
        SelectionItem::new(false, Path::new(name))
    }

    fn folder(name: &str) -> SelectionItem {
        SelectionItem::new(true, Path::new(name))
    }

    #[test]
    fn parses_extended_contributions() -> PluginResult<()> {
        let manifest = Manifest::from_toml_str(&manifest_toml())?;
        let action = &manifest.contributions.actions["optimize"];
        assert_eq!(action.label, "Optimize");
        assert_eq!(action.group.as_deref(), Some("Tools"));
        assert_eq!(action.target, ActionTarget::Files);
        assert_eq!(action.form.len(), 4);
        assert_eq!(action.form[0].kind, FormKind::Radio);
        assert_eq!(action.form[1].kind, FormKind::Range);
        let Some(preview) = manifest.contributions.preview.as_ref() else {
            return Err(PluginError::State("missing preview".to_owned()));
        };
        assert_eq!(preview.priority, PreviewPriority::Override);
        Ok(())
    }

    #[test]
    fn rejects_select_without_options() {
        let toml = manifest_toml()
            .replace("kind = \"radio\"", "kind = \"select\"")
            .replace("options = [\n  { value = \"fast\", label = \"Fast\" },\n  { value = \"max\", label = \"Max\" },\n]", "");
        assert!(matches!(
            Manifest::from_toml_str(&toml),
            Err(PluginError::Manifest(_))
        ));
    }

    #[test]
    fn rejects_duplicate_form_ids_and_bad_bounds() {
        let dup = manifest_toml().replace("id = \"count\"", "id = \"level\"");
        assert!(matches!(
            Manifest::from_toml_str(&dup),
            Err(PluginError::Manifest(_))
        ));
        let bounds = manifest_toml().replace("max = 10.0", "max = 0.5");
        assert!(matches!(
            Manifest::from_toml_str(&bounds),
            Err(PluginError::Manifest(_))
        ));
    }

    #[test]
    fn matches_actions_by_extension_target_and_count() -> PluginResult<()> {
        let manifest = Manifest::from_toml_str(&manifest_toml())?;
        let items = vec![file("a.xlsx"), file("b.XLS")];
        let ids: Vec<&str> = matching_actions(&manifest, &items)
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert_eq!(ids, vec!["optimize"]);

        // 扩展名不匹配 / 目录混入 / 超过 max_selection / 空选择都不匹配。
        assert!(matching_actions(&manifest, &[file("a.txt")]).is_empty());
        assert!(matching_actions(&manifest, &[file("a.xlsx"), folder("d")]).is_empty());
        let three = vec![file("a.xlsx"), file("b.xlsx"), file("c.xlsx")];
        assert!(matching_actions(&manifest, &three).is_empty());
        assert!(matching_actions(&manifest, &[]).is_empty());

        // 目录动作只匹配目录。
        let dirs = vec![folder("d1")];
        let ids: Vec<&str> = matching_actions(&manifest, &dirs)
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert_eq!(ids, vec!["open_dirs"]);
        Ok(())
    }

    #[test]
    fn preview_matches_extension_case_insensitively() -> PluginResult<()> {
        let manifest = Manifest::from_toml_str(&manifest_toml())?;
        let Some(preview) = manifest.contributions.preview.as_ref() else {
            return Err(PluginError::State("missing preview".to_owned()));
        };
        assert!(preview_matches(preview, extension_of(Path::new("book.XLSX")).as_deref()));
        assert!(!preview_matches(preview, extension_of(Path::new("book.txt")).as_deref()));
        assert!(!preview_matches(preview, None));
        Ok(())
    }

    #[test]
    fn validate_form_fills_defaults_and_checks_bounds() -> PluginResult<()> {
        let manifest = Manifest::from_toml_str(&manifest_toml())?;
        let fields = &manifest.contributions.actions["optimize"].form;

        // 全部走默认值：level=fast、count=3、backup=true、note 为空。
        let ok = validate_form(fields, &[])?;
        assert_eq!(
            ok,
            vec![
                ("level".to_owned(), "fast".to_owned()),
                ("count".to_owned(), "3".to_owned()),
                ("backup".to_owned(), "true".to_owned()),
                ("note".to_owned(), String::new()),
            ]
        );

        // 用户提交覆盖默认值。
        let custom = validate_form(
            fields,
            &[
                ("level".to_owned(), "max".to_owned()),
                ("count".to_owned(), "7".to_owned()),
                ("backup".to_owned(), "false".to_owned()),
                ("note".to_owned(), "  hi  ".to_owned()),
            ],
        )?;
        assert_eq!(custom[0].1, "max");
        assert_eq!(custom[1].1, "7");
        assert_eq!(custom[2].1, "false");
        assert_eq!(custom[3].1, "hi");

        // 越界、非数字、非法选项都被拒。
        assert!(matches!(
            validate_form(fields, &[("count".to_owned(), "99".to_owned())]),
            Err(PluginError::Guest(_))
        ));
        assert!(matches!(
            validate_form(fields, &[("count".to_owned(), "abc".to_owned())]),
            Err(PluginError::Guest(_))
        ));
        assert!(matches!(
            validate_form(fields, &[("level".to_owned(), "turbo".to_owned())]),
            Err(PluginError::Guest(_))
        ));
        Ok(())
    }

    #[test]
    fn matches_columns_badges_and_properties_by_target_and_extension() -> PluginResult<()> {
        let toml = format!(
            r#"{}
[[contributions.columns]]
id = "any"
label = "Any"

[[contributions.columns]]
id = "dwg_only"
label = "DWG"
extensions = ["dwg"]
target = "files"

[[contributions.columns]]
id = "dirs"
label = "Dirs"
target = "folders"

[[contributions.badges]]
id = "dwg_badge"
extensions = ["DWG"]

[contributions.properties]
extensions = ["dwg"]
"#,
            manifest_toml()
        );
        let manifest = Manifest::from_toml_str(&toml)?;
        let ext = extension_of(Path::new("plan.DWG"));
        let ids: Vec<&str> = matching_columns(&manifest, false, ext.as_deref())
            .into_iter()
            .map(|c| c.id.as_str())
            .collect();
        assert_eq!(ids, vec!["any", "dwg_only"]);
        // 扩展名不匹配：只留不限扩展名的列。
        let ids: Vec<&str> = matching_columns(&manifest, false, Some("txt"))
            .into_iter()
            .map(|c| c.id.as_str())
            .collect();
        assert_eq!(ids, vec!["any"]);
        // 目录只匹配不限扩展名且 target 包含目录的列。
        let ids: Vec<&str> = matching_columns(&manifest, true, None)
            .into_iter()
            .map(|c| c.id.as_str())
            .collect();
        assert_eq!(ids, vec!["any", "dirs"]);
        // 徽章按扩展名匹配；属性贡献点按扩展名匹配。
        assert_eq!(
            matching_badges(&manifest, false, Some("dwg")).len(),
            1
        );
        assert!(matching_badges(&manifest, false, Some("txt")).is_empty());
        let props = manifest.contributions.properties.as_ref();
        assert!(props.is_some_and(|p| properties_matches(p, false, Some("dwg"))));
        assert!(props.is_some_and(|p| !properties_matches(p, false, Some("txt"))));
        assert!(props.is_some_and(|p| !properties_matches(p, true, None)));
        Ok(())
    }

    #[test]
    fn validate_form_requires_required_fields() {
        let fields = vec![FormField {
            id: "name".to_owned(),
            label: "Name".to_owned(),
            kind: FormKind::Text,
            required: true,
            default: None,
            options: vec![FormOption {
                value: "a".to_owned(),
                label: String::new(),
            }],
            min: None,
            max: None,
            step: None,
            description: String::new(),
        }];
        assert!(matches!(
            validate_form(&fields, &[]),
            Err(PluginError::Guest(_))
        ));
        assert!(validate_form(&fields, &[("name".to_owned(), "ok".to_owned())]).is_ok());
    }

    #[test]
    fn matches_provider_prefix_filters_and_text_extractors() -> PluginResult<()> {
        let toml = format!(
            r#"{}
[[contributions.search.providers]]
id = "demo"
label = "Demo"
prefix = "demo:"

[[contributions.filters]]
id = "big"
label = "Big"
extensions = ["log"]
target = "files"

[[contributions.text_extractors]]
id = "cadx"
label = "CADX"
extensions = [".cadx"]
"#,
            manifest_toml()
        );
        let manifest = Manifest::from_toml_str(&toml)?;
        let Some(search) = manifest.contributions.search.as_ref() else {
            return Err(PluginError::State("missing search".to_owned()));
        };
        let provider = &search.providers[0];
        assert_eq!(provider_prefix_text(provider, "demo:hello"), Some("hello"));
        assert_eq!(provider_prefix_text(provider, "DEMO: x"), Some("x"));
        assert_eq!(provider_prefix_text(provider, "dem"), None);
        assert_eq!(provider_prefix_text(provider, "other:hello"), None);

        let filters = matching_filters(&manifest, false, Some("log"));
        assert_eq!(filters.len(), 1);
        assert!(matching_filters(&manifest, false, Some("txt")).is_empty());
        assert!(matching_filters(&manifest, true, None).is_empty());

        let extractors = matching_text_extractors(&manifest, extension_of(Path::new("a.CADX")).as_deref());
        assert_eq!(extractors.len(), 1);
        assert!(text_extractor_matches(extractors[0], Some("cadx")));
        assert!(matching_text_extractors(&manifest, Some("bin")).is_empty());
        Ok(())
    }
}
