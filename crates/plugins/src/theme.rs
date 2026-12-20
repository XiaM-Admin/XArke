//! 纯数据插件（主题包 / 文件图标包）资产的解析与安全校验。
//!
//! 主题包只需 `assets/theme.json`，以语义调色板补丁的形式描述浅色 / 深色两套色彩；缺失字段
//! 继承宿主基线主题。图标包只需 `assets/icons.json` 与 `assets/icons/*.svg`，把扩展名或
//! 文件名映射到经清洗的 SVG 文本；损坏或缺失的条目记录告警并忽略（宿主回退默认图标）。

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use serde::Deserialize;

use crate::error::{PluginError, PluginResult};
use crate::ui::{MAX_ICON_BYTES, sanitize_svg_icon};
use crate::util::sha256_hex;

/// 主题包资产相对插件目录的路径。
pub const THEME_ASSET_PATH: &str = "assets/theme.json";
/// 图标包映射表相对插件目录的路径。
pub const ICON_PACK_ASSET_PATH: &str = "assets/icons.json";

/// 主题 JSON 文本的最大字节数（64 KiB）。
const MAX_THEME_JSON_BYTES: usize = 64 * 1024;
/// 图标包映射表的最大字节数（256 KiB）。
const MAX_ICON_PACK_JSON_BYTES: usize = 256 * 1024;
/// 图标包最多容纳的映射条目数。
const MAX_ICON_ENTRIES: usize = 512;
/// 文本与表面之间的最低对比度（WCAG AA 正文）。
pub const MIN_TEXT_CONTRAST: f32 = 4.5;
/// 按钮文字与信号色之间的最低对比度。
pub const MIN_ON_SIGNAL_CONTRAST: f32 = 3.0;
/// 信号色与表面之间的最低对比度。
pub const MIN_SIGNAL_CONTRAST: f32 = 3.0;
/// 文本与底框（ground）同时提供时的最低对比度。
pub const MIN_GROUND_CONTRAST: f32 = 3.0;

/// 一套主题分节（浅色或深色）的语义色补丁：`None` 字段继承宿主基线主题。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ThemeSection {
    /// 窗口底框色。
    pub ground: Option<u32>,
    /// 内容纸面色（列表背景）。
    pub surface: Option<u32>,
    /// 浮层色（菜单、弹窗）。
    pub overlay: Option<u32>,
    /// 主文本色。
    pub ink: Option<u32>,
    /// 强调色（信号色）。
    pub signal: Option<u32>,
    /// 危险 / 错误色。
    pub danger: Option<u32>,
    /// 错误提示条背景色。
    pub danger_surface: Option<u32>,
    /// 已同步云文件色。
    pub synced: Option<u32>,
    /// 对比视图：仅一侧存在的条目色。
    pub diff_unique: Option<u32>,
    /// 对比视图：两侧版本不同的条目色。
    pub diff_changed: Option<u32>,
    /// 信号色上的文字色。
    pub on_signal: Option<u32>,
    /// 遮罩底色。
    pub veil: Option<u32>,
}

/// 解析后的完整主题包。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemePackage {
    /// 主题展示名（缺省为空，宿主回退用插件名）。
    pub name: String,
    /// 浅色分节；缺省时完全继承宿主浅色基线。
    pub light: Option<ThemeSection>,
    /// 深色分节；缺省时完全继承宿主深色基线。
    pub dark: Option<ThemeSection>,
}

/// 解析 `assets/theme.json` 文本：校验字段白名单、颜色格式、必需令牌与对比度下限。
pub fn parse_theme_package(json: &str) -> PluginResult<ThemePackage> {
    if json.len() > MAX_THEME_JSON_BYTES {
        return Err(PluginError::Manifest(format!(
            "theme.json 共 {} 字节，超过上限 {MAX_THEME_JSON_BYTES}",
            json.len()
        )));
    }
    let raw: RawPackage = serde_json::from_str(json)
        .map_err(|e| PluginError::Manifest(format!("theme.json 无法解析：{e}")))?;
    let light = raw
        .light
        .map(|section| section.into_section("light"))
        .transpose()?;
    let dark = raw
        .dark
        .map(|section| section.into_section("dark"))
        .transpose()?;
    if light.is_none() && dark.is_none() {
        return Err(PluginError::Manifest(
            "theme.json 至少需要 light 或 dark 其中之一".to_owned(),
        ));
    }
    Ok(ThemePackage {
        name: raw.name.unwrap_or_default().trim().to_owned(),
        light,
        dark,
    })
}

/// 从插件目录读取并校验主题包（`assets/theme.json`，最大 64 KiB）。
pub fn load_theme_package(plugin_dir: &Path) -> PluginResult<ThemePackage> {
    let path = plugin_dir.join(THEME_ASSET_PATH);
    let meta = std::fs::metadata(&path)?;
    if meta.len() > MAX_THEME_JSON_BYTES as u64 {
        return Err(PluginError::Manifest(format!(
            "{} 共 {} 字节，超过上限 {MAX_THEME_JSON_BYTES}",
            path.display(),
            meta.len()
        )));
    }
    let text = std::fs::read_to_string(&path)?;
    parse_theme_package(&text)
}

/// 解析后的文件图标包：`extensions` 键为小写扩展名（不含点），`names` 键为小写文件名；
/// 值为经清洗的 SVG 文本。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IconPack {
    /// 扩展名 → 清洗后的 SVG 文本。
    pub extensions: BTreeMap<String, String>,
    /// 精确文件名（小写）→ 清洗后的 SVG 文本。
    pub names: BTreeMap<String, String>,
    /// 被忽略条目的告警（损坏、缺失或未通过安全清洗）。
    pub warnings: Vec<String>,
}

impl IconPack {
    /// 按文件名（可含扩展名）查找覆盖图标：先精确文件名，再扩展名（大小写不敏感）。
    #[must_use]
    pub fn svg_for(&self, file_name: &str) -> Option<&str> {
        let lower = file_name.to_lowercase();
        if let Some(svg) = self.names.get(&lower) {
            return Some(svg);
        }
        let (_, ext) = lower.rsplit_once('.')?;
        self.extensions.get(ext).map(String::as_str)
    }

    /// 合并另一份图标包（后者覆盖前者）。
    pub fn merge(&mut self, other: Self) {
        self.extensions.extend(other.extensions);
        self.names.extend(other.names);
        self.warnings.extend(other.warnings);
    }
}

/// 从插件目录加载图标包（`assets/icons.json` + `assets/icons/*.svg`）。
pub fn load_icon_pack(plugin_dir: &Path) -> PluginResult<IconPack> {
    let path = plugin_dir.join(ICON_PACK_ASSET_PATH);
    let meta = std::fs::metadata(&path)?;
    if meta.len() > MAX_ICON_PACK_JSON_BYTES as u64 {
        return Err(PluginError::Manifest(format!(
            "{} 共 {} 字节，超过上限 {MAX_ICON_PACK_JSON_BYTES}",
            path.display(),
            meta.len()
        )));
    }
    let text = std::fs::read_to_string(&path)?;
    parse_icon_pack(plugin_dir, &text)
}

/// 解析图标包映射表并按插件目录内的 SVG 文件求值；损坏条目记录告警并忽略。
pub fn parse_icon_pack(plugin_dir: &Path, json: &str) -> PluginResult<IconPack> {
    if json.len() > MAX_ICON_PACK_JSON_BYTES {
        return Err(PluginError::Manifest(format!(
            "icons.json 共 {} 字节，超过上限 {MAX_ICON_PACK_JSON_BYTES}",
            json.len()
        )));
    }
    let raw: RawIconPack = serde_json::from_str(json)
        .map_err(|e| PluginError::Manifest(format!("icons.json 无法解析：{e}")))?;
    let total = raw.extensions.len() + raw.names.len();
    if total > MAX_ICON_ENTRIES {
        return Err(PluginError::Manifest(format!(
            "icons.json 共 {total} 条映射，超过上限 {MAX_ICON_ENTRIES}"
        )));
    }
    let assets_root = std::fs::canonicalize(plugin_dir.join("assets")).ok();
    let mut pack = IconPack::default();
    for (ext, rel) in &raw.extensions {
        let key = normalize_extension(ext);
        if key.is_empty() {
            pack.warnings
                .push(format!("忽略非法扩展名映射 `{ext}`"));
            continue;
        }
        match resolve_sanitized_svg(assets_root.as_deref(), rel) {
            Ok(svg) => {
                pack.extensions.insert(key, svg);
            }
            Err(reason) => pack
                .warnings
                .push(format!("忽略扩展名 `{ext}` 的图标 `{rel}`：{reason}")),
        }
    }
    for (name, rel) in &raw.names {
        let key = name.trim().to_lowercase();
        if key.is_empty()
            || key.len() > 128
            || key.contains(['/', '\\', '\0'])
            || key.chars().any(char::is_control)
        {
            pack.warnings
                .push(format!("忽略非法文件名映射 `{name}`"));
            continue;
        }
        match resolve_sanitized_svg(assets_root.as_deref(), rel) {
            Ok(svg) => {
                pack.names.insert(key, svg);
            }
            Err(reason) => pack
                .warnings
                .push(format!("忽略文件名 `{name}` 的图标 `{rel}`：{reason}")),
        }
    }
    Ok(pack)
}

/// 归一化扩展名：去空白与前导点、转小写；仅允许字母数字与 `-`/`_`/`+`，最长 24 字符。
fn normalize_extension(ext: &str) -> String {
    let key = ext.trim().trim_start_matches('.').to_lowercase();
    let valid = !key.is_empty()
        && key.len() <= 24
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'+'));
    if valid { key } else { String::new() }
}

/// 把映射表中的相对路径解析到 `assets/` 之内，读取并清洗 SVG。
fn resolve_sanitized_svg(
    assets_root: Option<&Path>,
    rel: &str,
) -> Result<String, String> {
    let rel_path = Path::new(rel);
    if rel.is_empty()
        || rel_path.is_absolute()
        || rel_path
            .components()
            .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
        || rel.contains('\\')
    {
        return Err("路径必须是 assets 下的相对路径".to_owned());
    }
    let Some(root) = assets_root else {
        return Err("assets 目录不存在".to_owned());
    };
    let candidate: PathBuf = root.join(rel_path);
    let canonical = std::fs::canonicalize(&candidate).map_err(|e| e.to_string())?;
    if !canonical.starts_with(root) {
        return Err("图标路径越出 assets 目录".to_owned());
    }
    let meta = std::fs::metadata(&canonical).map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("不是文件".to_owned());
    }
    if meta.len() > MAX_ICON_BYTES as u64 {
        return Err(format!("共 {} 字节，超过上限 {MAX_ICON_BYTES}", meta.len()));
    }
    let bytes = std::fs::read(&canonical).map_err(|e| e.to_string())?;
    let text = String::from_utf8(bytes).map_err(|_e| "不是 UTF-8 文本".to_owned())?;
    sanitize_svg_icon(&text).ok_or_else(|| "SVG 未通过安全清洗".to_owned())
}

/// 计算两种 sRGB 颜色（`0xRRGGBB`）之间的 WCAG 2.x 对比度。
#[must_use]
pub fn contrast_ratio(a: u32, b: u32) -> f32 {
    let la = relative_luminance(a);
    let lb = relative_luminance(b);
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

/// WCAG 相对亮度。
fn relative_luminance(color: u32) -> f32 {
    let channel = |shift: u32| {
        let c = ((color >> shift) & 0xff) as f32 / 255.;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
}

/// 校验对比度下限并返回首个违规说明。
fn check_contrast(
    section: &str,
    what: &str,
    fg: u32,
    bg: u32,
    minimum: f32,
) -> PluginResult<()> {
    let ratio = contrast_ratio(fg, bg);
    if ratio + f32::EPSILON < minimum {
        return Err(PluginError::Manifest(format!(
            "主题 {section} 分节对比度不足：{what} 仅 {ratio:.2}:1，要求至少 {minimum}:1"
        )));
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPackage {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    light: Option<RawSection>,
    #[serde(default)]
    dark: Option<RawSection>,
}

/// `theme.json` 中每个颜色字段都是 `#rrggbb` 字符串。
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSection {
    #[serde(default)]
    ground: Option<String>,
    #[serde(default)]
    surface: Option<String>,
    #[serde(default)]
    overlay: Option<String>,
    #[serde(default)]
    ink: Option<String>,
    #[serde(default)]
    signal: Option<String>,
    #[serde(default)]
    danger: Option<String>,
    #[serde(default)]
    danger_surface: Option<String>,
    #[serde(default)]
    synced: Option<String>,
    #[serde(default)]
    diff_unique: Option<String>,
    #[serde(default)]
    diff_changed: Option<String>,
    #[serde(default)]
    on_signal: Option<String>,
    #[serde(default)]
    veil: Option<String>,
}

impl RawSection {
    /// 把原始字符串分节转换为已解析的颜色分节并做必需令牌与对比度校验。
    fn into_section(self, section: &str) -> PluginResult<ThemeSection> {
        let parse = |field: &str, value: Option<String>| -> PluginResult<Option<u32>> {
            value
                .map(|v| {
                    parse_hex_color(&v).ok_or_else(|| {
                        PluginError::Manifest(format!(
                            "主题 {section} 分节的 `{field}` 颜色 `{v}` 非法（需 #rrggbb）"
                        ))
                    })
                })
                .transpose()
        };
        let out = ThemeSection {
            ground: parse("ground", self.ground)?,
            surface: parse("surface", self.surface)?,
            overlay: parse("overlay", self.overlay)?,
            ink: parse("ink", self.ink)?,
            signal: parse("signal", self.signal)?,
            danger: parse("danger", self.danger)?,
            danger_surface: parse("danger_surface", self.danger_surface)?,
            synced: parse("synced", self.synced)?,
            diff_unique: parse("diff_unique", self.diff_unique)?,
            diff_changed: parse("diff_changed", self.diff_changed)?,
            on_signal: parse("on_signal", self.on_signal)?,
            veil: parse("veil", self.veil)?,
        };
        let required = |value: Option<u32>, field: &str| -> PluginResult<u32> {
            value.ok_or_else(|| {
                PluginError::Manifest(format!(
                    "主题 {section} 分节缺少必需色彩令牌 `{field}`"
                ))
            })
        };
        let surface = required(out.surface, "surface")?;
        let ink = required(out.ink, "ink")?;
        let signal = required(out.signal, "signal")?;
        let on_signal = required(out.on_signal, "on_signal")?;
        check_contrast(section, "ink / surface", ink, surface, MIN_TEXT_CONTRAST)?;
        check_contrast(
            section,
            "on_signal / signal",
            on_signal,
            signal,
            MIN_ON_SIGNAL_CONTRAST,
        )?;
        check_contrast(
            section,
            "signal / surface",
            signal,
            surface,
            MIN_SIGNAL_CONTRAST,
        )?;
        if let Some(ground) = out.ground {
            check_contrast(section, "ink / ground", ink, ground, MIN_GROUND_CONTRAST)?;
        }
        Ok(out)
    }
}

/// 解析 `#rrggbb` 颜色。
fn parse_hex_color(text: &str) -> Option<u32> {
    let hex = text.trim().strip_prefix('#')?;
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(hex, 16).ok()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawIconPack {
    #[serde(default)]
    extensions: BTreeMap<String, String>,
    #[serde(default)]
    names: BTreeMap<String, String>,
}

/// 由插件 ID 与图标包内容派生的稳定内容哈希（供宿主资源路径去重）。
#[must_use]
pub fn icon_pack_digest(pack: &IconPack) -> String {
    let mut data = Vec::new();
    for (ext, svg) in &pack.extensions {
        data.extend_from_slice(ext.as_bytes());
        data.extend_from_slice(svg.as_bytes());
    }
    for (name, svg) in &pack.names {
        data.extend_from_slice(name.as_bytes());
        data.extend_from_slice(svg.as_bytes());
    }
    sha256_hex(&data)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 一份合法的示例主题 JSON（浅色与深色分节）。
    fn sample_theme_json() -> &'static str {
        r##"{
  "name": "Ocean",
  "light": {
    "surface": "#fbfcfe",
    "ink": "#16202c",
    "signal": "#0b5fd0",
    "on_signal": "#ffffff",
    "ground": "#eef2f7"
  },
  "dark": {
    "surface": "#141b24",
    "ink": "#e6edf5",
    "signal": "#6cb6ff",
    "on_signal": "#0c1520",
    "ground": "#0d1219"
  }
}"##
    }

    #[test]
    fn parses_valid_theme_package() {
        let pkg = parse_theme_package(sample_theme_json()).expect("theme");
        assert_eq!(pkg.name, "Ocean");
        let light = pkg.light.expect("light");
        assert_eq!(light.ink, Some(0x16202c));
        assert_eq!(light.on_signal, Some(0xffffff));
        assert_eq!(light.overlay, None);
        let dark = pkg.dark.expect("dark");
        assert_eq!(dark.surface, Some(0x141b24));
    }

    #[test]
    fn theme_missing_required_token_is_rejected() {
        let json = r##"{"light": {"surface": "#ffffff", "ink": "#111111", "signal": "#0b5fd0"}}"##;
        let err = parse_theme_package(json).expect_err("missing on_signal");
        assert!(err.to_string().contains("on_signal"), "{err}");
    }

    #[test]
    fn theme_rejects_low_contrast_pairs() {
        // 白字白底：ink 与 surface 对比度 1:1。
        let json = r##"{"light": {"surface": "#ffffff", "ink": "#fafafa", "signal": "#0b5fd0", "on_signal": "#ffffff"}}"##;
        let err = parse_theme_package(json).expect_err("low contrast");
        assert!(err.to_string().contains("ink / surface"), "{err}");
        // 按钮文字与信号色同色：on_signal / signal 1:1。
        let json = r##"{"light": {"surface": "#ffffff", "ink": "#111111", "signal": "#0b5fd0", "on_signal": "#0b5fd0"}}"##;
        let err = parse_theme_package(json).expect_err("low on_signal contrast");
        assert!(err.to_string().contains("on_signal / signal"), "{err}");
    }

    #[test]
    fn theme_rejects_bad_hex_unknown_fields_and_empty() {
        let bad_hex = r##"{"light": {"surface": "white", "ink": "#111111", "signal": "#0b5fd0", "on_signal": "#ffffff"}}"##;
        assert!(parse_theme_package(bad_hex).is_err());
        let unknown = r##"{"light": {"surface": "#ffffff", "ink": "#111111", "signal": "#0b5fd0", "on_signal": "#ffffff"}, "extra": 1}"##;
        assert!(parse_theme_package(unknown).is_err());
        assert!(parse_theme_package("{}").is_err());
        assert!(parse_theme_package("not json").is_err());
    }

    #[test]
    fn contrast_ratio_matches_wcag_reference() {
        let white_black = contrast_ratio(0xffffff, 0x000000);
        assert!((white_black - 21.0).abs() < 0.01, "{white_black}");
        let same = contrast_ratio(0x123456, 0x123456);
        assert!((same - 1.0).abs() < 0.001, "{same}");
        let blue_on_white = contrast_ratio(0xffffff, 0x0b5fd0);
        assert!(blue_on_white > 5.0, "{blue_on_white}");
    }

    /// 在临时目录里写一份带合法 SVG 与恶意 SVG 的图标包并加载。
    fn write_icon_pack(dir: &Path, pack_json: &str, files: &[(&str, &str)]) {
        let icons_dir = dir.join("assets").join("icons");
        std::fs::create_dir_all(&icons_dir).unwrap();
        for (rel, body) in files {
            let path = dir.join("assets").join(rel);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(path, body).unwrap();
        }
        std::fs::write(dir.join(ICON_PACK_ASSET_PATH), pack_json).unwrap();
    }

    const GOOD_SVG: &str =
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path d="M2 2h12v12H2z" fill="#0b5fd0"/></svg>"##;

    #[test]
    fn icon_pack_loads_and_sanitizes_entries() {
        let dir = tempfile::tempdir().unwrap();
        let json = r#"{
  "extensions": {"rs": "icons/rust.svg", ".MD": "icons/rust.svg", "bad": "icons/missing.svg", "evil": "icons/evil.svg"},
  "names": {"Makefile": "icons/rust.svg"}
}"#;
        write_icon_pack(
            dir.path(),
            json,
            &[
                ("icons/rust.svg", GOOD_SVG),
                (
                    "icons/evil.svg",
                    r#"<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script></svg>"#,
                ),
            ],
        );
        let pack = load_icon_pack(dir.path()).expect("load pack");
        assert!(pack.extensions.contains_key("rs"));
        assert!(pack.extensions.contains_key("md"));
        assert!(!pack.extensions.contains_key("bad"));
        assert!(!pack.extensions.contains_key("evil"));
        assert_eq!(pack.names.get("makefile").map(String::as_str), Some(GOOD_SVG.trim()));
        assert_eq!(pack.warnings.len(), 2, "{:?}", pack.warnings);
        assert_eq!(pack.svg_for("lib.RS").map(str::trim), Some(GOOD_SVG.trim()));
        assert_eq!(pack.svg_for("Makefile").map(str::trim), Some(GOOD_SVG.trim()));
        assert!(pack.svg_for("other.txt").is_none());
    }

    #[test]
    fn icon_pack_rejects_traversal_and_foreign_object() {
        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("outside.svg");
        std::fs::write(&outside, GOOD_SVG).unwrap();
        let json = r#"{
  "extensions": {
    "a": "../outside.svg",
    "b": "/etc/passwd",
    "c": "icons/foreign.svg",
    "d": "https://example.com/x.svg"
  }
}"#;
        write_icon_pack(
            dir.path(),
            json,
            &[(
                "icons/foreign.svg",
                "<svg xmlns=\"http://www.w3.org/2000/svg\"><foreignObject><div/></foreignObject></svg>",
            )],
        );
        let pack = load_icon_pack(dir.path()).expect("load pack");
        assert!(pack.extensions.is_empty(), "{:?}", pack.extensions);
        assert_eq!(pack.warnings.len(), 4, "{:?}", pack.warnings);
    }

    #[test]
    fn icon_pack_rejects_too_many_entries_and_bad_json() {
        use std::fmt::Write as _;
        let dir = tempfile::tempdir().unwrap();
        let mut map = String::from("{\"extensions\": {");
        for i in 0..600 {
            if i > 0 {
                map.push(',');
            }
            let _ = write!(map, "\"e{i}\": \"icons/x.svg\"");
        }
        map.push_str("}}");
        let err = parse_icon_pack(dir.path(), &map).expect_err("too many");
        assert!(err.to_string().contains("超过上限"), "{err}");
        assert!(parse_icon_pack(dir.path(), "{").is_err());
    }
}
