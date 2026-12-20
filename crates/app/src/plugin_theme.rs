//! 纯数据插件（主题包 / 文件图标包）在宿主侧的同步与生效。
//!
//! 主题包：设置里选中的主题包 id（`Settings::plugin_theme`）对应已启用 `kind = "theme"` 插件
//! 的 `assets/theme.json`，转换为 [`crate::theme`] 的调色板覆盖；插件被卸载 / 禁用或资产损坏
//! 时自动回退默认主题并清空设置。图标包：汇总所有已启用 `kind = "icon-pack"` 插件的扩展名 /
//! 文件名 → SVG 映射，经 `pluginicon/` 资源路径供列表图标渲染（缺失条目回退 Arke 默认图标）。

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::OnceLock;

use arke_plugins::manifest::PluginKind;
use arke_plugins::{IconPack, ThemePackage};
use gpui::{App, SharedString};
use parking_lot::{Mutex, RwLock};

use crate::plugins::PluginService;
use crate::settings::SettingsStore;

/// 设置 › 外观里可选的插件主题。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ThemeChoice {
    /// 插件 ID（存入 `Settings::plugin_theme`）。
    pub(crate) plugin_id: String,
    /// 插件展示名。
    pub(crate) name: String,
}

/// 上一次同步的键：`(选中的主题 id, 插件贡献修订号)`，避免重复读盘。
static LAST_SYNC: Mutex<Option<(Option<String>, u64)>> = Mutex::new(None);

/// 生效中的图标包映射（值为 `pluginicon/*.svg` 资源路径）。
#[derive(Default)]
struct IconRegistry {
    by_ext: HashMap<String, SharedString>,
    by_name: HashMap<String, SharedString>,
}

/// 图标包映射表（每次 `sync` 重建）。
static ICON_PACK: OnceLock<RwLock<IconRegistry>> = OnceLock::new();

/// 已清洗 SVG 字节 → 资源路径的注册表（与 `plugin_ui::svg_cache` 同构）。
static ICON_SVG: OnceLock<RwLock<HashMap<String, &'static [u8]>>> = OnceLock::new();

fn registry() -> &'static RwLock<IconRegistry> {
    ICON_PACK.get_or_init(|| RwLock::new(IconRegistry::default()))
}

/// 当前启用插件提供可选的主题包列表（按插件 ID 升序）。
pub(crate) fn theme_choices(cx: &App) -> Vec<ThemeChoice> {
    let Some(service) = PluginService::global(cx) else {
        return Vec::new();
    };
    service
        .installed()
        .into_iter()
        .filter(|record| {
            record.enabled
                && service
                    .manifest_for(record)
                    .is_some_and(|manifest| manifest.kind() == PluginKind::Theme)
        })
        .map(|record| ThemeChoice {
            plugin_id: record.id,
            name: record.name,
        })
        .collect()
}

/// 同步插件主题与图标包状态（按 `(设置, 插件修订号)` 缓存，状态不变时零开销）。
///
/// 在 [`crate::workspace::apply_theme`] 与插件安装 / 卸载 / 启停 / 回滚后调用。
pub(crate) fn sync(cx: &mut App) {
    let Some(service) = PluginService::global(cx) else {
        return;
    };
    let store = SettingsStore::global(cx);
    let wanted = store.read(cx).settings.plugin_theme.clone();
    let key = (wanted.clone(), service.revision());
    {
        let mut last = LAST_SYNC.lock();
        if *last == Some(key.clone()) {
            return;
        }
        *last = Some(key);
    }

    // —— 主题包 ——
    let mut clear_theme = false;
    let package = if let Some(id) = &wanted {
        if let Some(package) = theme_package_for(&service, id) {
            Some(package)
        } else {
            clear_theme = true;
            None
        }
    } else {
        None
    };
    crate::theme::set_plugin_palette(package.as_ref());
    if clear_theme {
        store.update(cx, |s, cx| {
            s.update(|st| st.plugin_theme = None, cx);
        });
    }

    // —— 图标包 ——
    let mut merged = IconPack::default();
    for record in service.installed() {
        if !record.enabled {
            continue;
        }
        let Some(manifest) = service.manifest_for(&record) else {
            continue;
        };
        if manifest.kind() != PluginKind::IconPack {
            continue;
        }
        let Some(dir) = service.plugin_dir_of(&record) else {
            continue;
        };
        match arke_plugins::load_icon_pack(&dir) {
            Ok(pack) => merged.merge(pack),
            Err(err) => log::warn!("loading icon pack {}: {err}", record.id),
        }
    }
    let by_ext: HashMap<String, SharedString> = merged
        .extensions
        .into_iter()
        .map(|(ext, svg)| (ext, register_icon_svg(&svg)))
        .collect();
    let by_name: HashMap<String, SharedString> = merged
        .names
        .into_iter()
        .map(|(name, svg)| (name, register_icon_svg(&svg)))
        .collect();
    *registry().write() = IconRegistry { by_ext, by_name };
    // 图标变化会让已缓存的列表图标失效：触发全窗口重绘。
    crate::theme::touch();
}

/// 读取已安装且启用的主题包插件；缺失 / 禁用 / 资产损坏返回 `None`。
fn theme_package_for(service: &PluginService, id: &str) -> Option<ThemePackage> {
    let record = service.installed().into_iter().find(|r| r.id == id)?;
    if !record.enabled {
        return None;
    }
    let manifest = service.manifest_for(&record)?;
    if manifest.kind() != PluginKind::Theme {
        return None;
    }
    let dir = service.plugin_dir_of(&record)?;
    match arke_plugins::load_theme_package(&dir) {
        Ok(package) => Some(package),
        Err(err) => {
            log::warn!("loading theme package {id}: {err}");
            None
        }
    }
}

/// 注册已清洗的图标包 SVG，返回 `pluginicon/<hash>.svg` 资源路径。
fn register_icon_svg(svg: &str) -> SharedString {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    svg.hash(&mut hasher);
    let hash = hasher.finish();
    let path = format!("pluginicon/{hash:016x}.svg");
    let map = ICON_SVG.get_or_init(|| RwLock::new(HashMap::new()));
    if !map.read().contains_key(&path) {
        let leaked: &'static [u8] = Box::leak(svg.as_bytes().to_vec().into_boxed_slice());
        map.write().insert(path.clone(), leaked);
    }
    path.into()
}

/// 按资源路径取回图标包 SVG 字节（供 `AssetSource::load` 路由）。
pub(crate) fn icon_svg_source(path: &str) -> Option<std::borrow::Cow<'static, [u8]>> {
    let map = ICON_SVG.get()?;
    let guard = map.read();
    guard.get(path).copied().map(std::borrow::Cow::Borrowed)
}

/// 文件列表条目是否有图标包覆盖（精确文件名优先，其次扩展名，大小写不敏感）。
pub(crate) fn icon_for_entry(entry: &arke_core::Entry) -> Option<SharedString> {
    let registry = ICON_PACK.get()?;
    let guard = registry.read();
    if guard.by_ext.is_empty() && guard.by_name.is_empty() {
        return None;
    }
    let lower = entry.name.to_lowercase();
    if let Some(path) = guard.by_name.get(&lower) {
        return Some(path.clone());
    }
    if entry.is_dir_like() {
        return None;
    }
    let (_, ext) = lower.rsplit_once('.')?;
    guard.by_ext.get(ext).cloned()
}

/// 清空已生效的图标包映射（测试隔离用）。
#[cfg(test)]
pub(crate) fn clear_for_test() {
    *registry().write() = IconRegistry::default();
    *LAST_SYNC.lock() = None;
    crate::theme::set_plugin_palette(None);
}
