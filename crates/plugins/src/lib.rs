//! Arke 插件宿主引擎。
//!
//! 本 crate 提供基于 `wasmtime` Component Model 与 WASI Preview 2 的插件运行时：
//!
//! * [`manifest`]：`plugin.toml` 清单的解析与静态校验；
//! * [`sandbox`]：默认拒绝的能力范围、路径防护与资源限额；
//! * [`runtime`]：引擎、调用级 `Store` 调度、epoch 超时与熔断器；
//! * [`watcher`]：本地插件目录扫描、加载与热重载；
//! * [`registry`]：R2 / 第三方源索引拉取、minisign 验签、下载与离线缓存；
//! * [`store`]：安全解压、事务性安装 / 更新 / 回滚 / 卸载与状态持久化。
//!
//! 对上层（`crates/app`）而言，入口是 [`PluginHost`] 与 [`PluginStore`]。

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
// 由 WIT 契约生成的组件绑定；`bindgen!` 生成的代码不满足本 crate 的中文文档
// 注释与 `pub` 可达性要求，故整体放宽其 lint。
#[allow(clippy::all, clippy::pedantic, missing_docs, unreachable_pub, reason = "wasmtime bindgen 生成的代码无法按项目规范手工改写")]
mod bindings {
    wasmtime::component::bindgen!({
        path: "wit/v1",
        world: "arke:plugin/plugin",
    });
}

pub mod cache;
pub mod error;
pub mod ext;
pub mod http;
pub mod manifest;
pub mod registry;
pub mod runtime;
pub mod sandbox;
pub mod store;
pub mod theme;
pub mod ui;
pub mod watcher;

mod util;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::RwLock;

pub use cache::{BatchGeneration, BatchToken, CellCache, CellKey};
pub use error::{PluginError, PluginResult};
pub use ext::{
    SelectionItem, action_matches, badge_matches, column_matches, filter_matches,
    matching_actions, matching_badges, matching_columns, matching_filters,
    matching_text_extractors, properties_matches, provider_prefix_text, text_extractor_matches,
    validate_form,
};
pub use http::HttpClient;
pub use registry::{
    FetchedIndex, PluginSource, RegistryClient, RegistryIndex, RegistryPlugin, RegistryVersion,
    Source,
};
pub use runtime::{
    CallRecord, CellBadge, CellValue, CircuitBreaker, EXTRACT_TEXT_TIMEOUT, FileRef,
    HOOK_CALL_TIMEOUT, HOOKS_INTERFACE, InitOutcome, LoadedPlugin, MAX_EXTRACT_TEXT_BYTES,
    PluginEngine, PreviewRender, RuntimeConfig, SEARCH_QUERY_TIMEOUT, SearchHit, UI_CALL_TIMEOUT,
    UI_INTERFACE,
};
pub use sandbox::ScopedCap;
pub use store::{permission_names, InstalledPlugin, PluginStore, StagedPackage};
pub use theme::{
    IconPack, ThemePackage, ThemeSection, contrast_ratio, load_icon_pack, load_theme_package,
    parse_icon_pack, parse_theme_package,
};
pub use watcher::{HotWatcher, LocalPluginLoader};

/// 插件宿主门面：持有引擎、本地加载器与插件注册表。
#[derive(Debug)]
pub struct PluginHost {
    engine: Arc<PluginEngine>,
    loader: LocalPluginLoader,
    plugins: RwLock<HashMap<String, Arc<LoadedPlugin>>>,
}

impl PluginHost {
    /// 以给定运行时配置与私有数据根目录创建宿主。
    pub fn new(config: RuntimeConfig, data_root: PathBuf) -> PluginResult<Self> {
        let engine = Arc::new(PluginEngine::new(&config)?);
        let loader = LocalPluginLoader::new(
            Arc::clone(&engine),
            data_root,
            config.circuit_threshold,
            config.circuit_retry_after,
        );
        Ok(Self {
            engine,
            loader,
            plugins: RwLock::new(HashMap::new()),
        })
    }

    /// 返回底层引擎的引用。
    #[must_use]
    pub fn engine(&self) -> &PluginEngine {
        &self.engine
    }

    /// 从单个插件目录加载并注册到内存注册表。
    pub fn load_dir(&self, dir: &Path) -> PluginResult<Arc<LoadedPlugin>> {
        let plugin = Arc::new(self.loader.load_plugin_dir(dir)?);
        self.plugins
            .write()
            .insert(plugin.manifest().plugin.id.clone(), Arc::clone(&plugin));
        Ok(plugin)
    }

    /// 重新加载指定插件目录（热重载）并替换注册表内的旧实例。
    pub fn reload(&self, dir: &Path) -> PluginResult<Arc<LoadedPlugin>> {
        let plugin = Arc::new(self.loader.load_plugin_dir(dir)?);
        self.plugins
            .write()
            .insert(plugin.manifest().plugin.id.clone(), Arc::clone(&plugin));
        Ok(plugin)
    }

    /// 扫描 `installed_root` 下所有插件目录并注册。
    pub fn load_all(&self, installed_root: &Path) -> PluginResult<Vec<Arc<LoadedPlugin>>> {
        let loaded = self.loader.load_all(installed_root)?;
        let registered: Vec<Arc<LoadedPlugin>> = loaded.into_iter().map(Arc::new).collect();
        let mut guard = self.plugins.write();
        for plugin in &registered {
            guard.insert(plugin.manifest().plugin.id.clone(), Arc::clone(plugin));
        }
        drop(guard);
        Ok(registered)
    }

    /// 故障隔离地扫描并注册所有插件。
    ///
    /// 返回成功注册的插件列表与 `(插件目录, 错误)` 失败列表，单个损坏插件不阻断
    /// 其余健康插件加载。
    pub fn load_all_isolated(
        &self,
        installed_root: &Path,
    ) -> (Vec<Arc<LoadedPlugin>>, Vec<(PathBuf, PluginError)>) {
        let (loaded, failures) = self.loader.load_all_isolated(installed_root);
        let registered: Vec<Arc<LoadedPlugin>> = loaded.into_iter().map(Arc::new).collect();
        let mut guard = self.plugins.write();
        for plugin in &registered {
            guard.insert(plugin.manifest().plugin.id.clone(), Arc::clone(plugin));
        }
        drop(guard);
        (registered, failures)
    }

    /// 按插件 ID 查找已注册插件。
    #[must_use]
    pub fn get(&self, id: &str) -> Option<Arc<LoadedPlugin>> {
        self.plugins.read().get(id).cloned()
    }

    /// 按插件 ID 调用 `init`，`timeout` 为本次调用时限。
    pub fn call_init(
        &self,
        id: &str,
        cap: &ScopedCap,
        timeout: Duration,
    ) -> PluginResult<InitOutcome> {
        let plugin = self
            .get(id)
            .ok_or_else(|| PluginError::InvalidId(format!("未注册的插件 `{id}`")))?;
        plugin.init(cap, timeout)
    }
}
