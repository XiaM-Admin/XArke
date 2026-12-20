//! Built-in feature plugins: optional features that can be switched off in Settings › Plugins.
//!
//! A plugin is a built-in part of Arke, not a downloaded package (the engine packs in `packs.rs`
//! are separate). Each plugin has a stable key stored in `Settings::plugins_disabled` when it is
//! turned off; an empty list means every plugin is on, so existing settings files keep today's
//! behaviour and future plugins start enabled. Unknown keys in the list are kept untouched.
//!
//! The second half of this module is the host side of the cloud plugin platform
//! ([`PluginService`]): a GPUI global wrapping `arke_plugins::PluginStore` and
//! `arke_plugins::RegistryClient`, with `win_http` as the [`HttpClient`] backend.

use crate::assets::Icon;
use crate::settings::Settings;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PluginId {
    VideoPreview,
    PdfPreview,
}

/// One built-in plugin: its id, the locale keys of its name and one-line description, and its
/// icon on the Plugins page.
pub(crate) struct Plugin {
    pub(crate) id: PluginId,
    pub(crate) name: &'static str,
    pub(crate) desc: &'static str,
    pub(crate) icon: Icon,
}

/// Every built-in plugin, in the order shown on the Plugins page.
pub(crate) const PLUGINS: &[Plugin] = &[
    Plugin {
        id: PluginId::VideoPreview,
        name: "plugins.video_preview",
        desc: "plugins.video_preview_desc",
        icon: Icon::Preview,
    },
    Plugin {
        id: PluginId::PdfPreview,
        name: "plugins.pdf_preview",
        desc: "plugins.pdf_preview_desc",
        icon: Icon::FtPdf,
    },
];

impl PluginId {
    /// The stable key stored in `Settings::plugins_disabled`.
    pub(crate) const fn key(self) -> &'static str {
        match self {
            Self::VideoPreview => "video_preview",
            Self::PdfPreview => "pdf_preview",
        }
    }

    /// The debug selector of the plugin's switch in Settings.
    pub(crate) const fn switch_id(self) -> &'static str {
        match self {
            Self::VideoPreview => "plugin-video_preview",
            Self::PdfPreview => "plugin-pdf_preview",
        }
    }
}

/// Whether the plugin is enabled (the default: only plugins listed as disabled are off).
pub(crate) fn enabled(id: PluginId, settings: &Settings) -> bool {
    !settings.plugins_disabled.iter().any(|key| key == id.key())
}

/// Turns a plugin on or off, keeping other keys (including ones from newer versions) as they are.
pub(crate) fn set_enabled(id: PluginId, on: bool, settings: &mut Settings) {
    let key = id.key();
    if on {
        settings.plugins_disabled.retain(|k| k != key);
    } else if !settings.plugins_disabled.iter().any(|k| k == key) {
        settings.plugins_disabled.push(key.to_owned());
    }
}

// ───────────────────────── Cloud plugin service ─────────────────────────

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use arke_plugins::manifest::{
    CommandContribution, FilterContribution, FormField, Manifest, SearchProviderContribution,
    TextExtractorContribution,
};
use arke_plugins::watcher::{MANIFEST_FILE, WASM_FILE};
use arke_plugins::{
    FileRef, HttpClient, InstalledPlugin, LocalPluginLoader, LoadedPlugin, PluginEngine,
    PluginError, PluginResult, PluginSource, PluginStore, RegistryClient, RegistryPlugin,
    RegistryVersion, RuntimeConfig, ScopedCap, SearchHit, SelectionItem, Source, StagedPackage,
};
use gpui::App;
use parking_lot::{Mutex, RwLock};

/// `crates/plugins` 的 [`HttpClient`] 在宿主侧的 WinHTTP 适配器。
///
/// 复用 `win_http`（Windows 证书库、系统代理、TLS 与 `Range` 断点续传）；本适配器
/// 只做错误映射，所有网络与磁盘操作都发生在调用方所在的（后台）线程。
struct WinHttpClient;

impl HttpClient for WinHttpClient {
    fn get_text(&self, url: &str) -> PluginResult<String> {
        crate::win_http::get_text(url, &[])
            .map_err(|err| PluginError::Network(err.to_string()))
    }

    fn download_resumed(
        &self,
        url: &str,
        file: &mut std::fs::File,
        progress: &mut dyn FnMut(u64, Option<u64>) -> bool,
    ) -> PluginResult<()> {
        crate::win_http::get_resumed_via(url, file, progress, None).map_err(|err| match err {
            crate::win_http::HttpError::Stopped => PluginError::Cancelled(
                "\u{4e0b}\u{8f7d}\u{5df2}\u{505c}\u{6b62}".to_owned(),
            ),
            crate::win_http::HttpError::Write(io) => PluginError::Io(io),
            other => PluginError::Network(other.to_string()),
        })
    }
}

/// 单个插件下载的实时进度（已写字节 / 总字节，`total` 为 `0` 表示未知）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PluginProgress {
    pub(crate) done: u64,
    pub(crate) total: u64,
}

impl PluginProgress {
    /// 0–100 的完成百分比；总字节未知时返回 `None`。
    pub(crate) fn percent(self) -> Option<u32> {
        (self.total > 0).then(|| {
            let done = self.done.min(self.total);
            u32::try_from(done.saturating_mul(100) / self.total).unwrap_or(100)
        })
    }
}

/// 所有插件下载共享的进度与取消状态。
struct DownloadState {
    active: Mutex<HashMap<String, (u64, u64)>>,
    cancel: Mutex<HashMap<String, Arc<AtomicBool>>>,
}

impl DownloadState {
    fn new() -> Self {
        Self {
            active: Mutex::new(HashMap::new()),
            cancel: Mutex::new(HashMap::new()),
        }
    }

    fn set(&self, id: &str, done: u64, total: u64) {
        self.active.lock().insert(id.to_owned(), (done, total));
    }

    fn clear(&self, id: &str) {
        self.active.lock().remove(id);
        self.cancel.lock().remove(id);
    }

    fn snapshot(&self, id: &str) -> Option<PluginProgress> {
        self.active
            .lock()
            .get(id)
            .map(|&(done, total)| PluginProgress { done, total })
    }

    fn cancel_flag(&self, id: &str) -> Arc<AtomicBool> {
        let mut flags = self.cancel.lock();
        let flag = flags
            .entry(id.to_owned())
            .or_insert_with(|| Arc::new(AtomicBool::new(false)));
        let flag = Arc::clone(flag);
        drop(flags);
        flag
    }

    fn cancel(&self, id: &str) {
        if let Some(flag) = self.cancel.lock().get(id) {
            flag.store(true, Ordering::Relaxed);
        }
    }
}

/// 下载、验签并解压后的待安装包：权限确认后由 [`PluginService::finish_install`] 落盘。
pub(crate) struct PreparedInstall {
    /// 暂存的插件包（被丢弃时自动清理临时目录）。
    pub(crate) staged: StagedPackage,
    /// 相对已授权限新增的权限名（首次安装即全部权限）。
    pub(crate) new_permissions: Vec<String>,
    /// 来源信任层级。
    pub(crate) source: PluginSource,
    /// 第三方源地址（官方 / 本地为空）。
    pub(crate) source_url: String,
}

/// 插件市场里的一条：索引条目及其来源。
#[derive(Clone, Debug)]
pub(crate) struct MarketEntry {
    /// 索引条目。
    pub(crate) plugin: RegistryPlugin,
    /// 该插件来自的分发源（下载与验签时使用）。
    pub(crate) source: Source,
}

/// 菜单里的一条插件动作（`MenuCommand::PluginAction(ix)` 按快照下标回查）。
#[derive(Clone, Debug)]
pub(crate) struct PluginActionRef {
    /// 插件 ID。
    pub(crate) plugin_id: String,
    /// 动作 ID。
    pub(crate) action_id: String,
    /// 菜单文案（清单中的 label）。
    pub(crate) label: String,
    /// 子菜单分组名。
    pub(crate) group: Option<String>,
}

/// 云端插件市场与本地插件商店的全局服务（GPUI [`gpui::Global`]）。
///
/// 只持有 `Arc` 句柄，克隆开销极小，可随 `background_spawn` 移入后台线程；UI 只读
/// 快照，真正的网络 / 验签 / 解压 / 哈希 / WASM 调用都跑在后台线程。
#[derive(Clone)]
pub(crate) struct PluginService {
    store: Arc<PluginStore>,
    client: Arc<RegistryClient>,
    loader: Arc<LocalPluginLoader>,
    progress: Arc<DownloadState>,
    market: Arc<RwLock<Vec<MarketEntry>>>,
    market_errors: Arc<RwLock<Vec<String>>>,
    actions: Arc<RwLock<Vec<PluginActionRef>>>,
    /// 贡献点快照修订号：安装、卸载、回滚、启停或挂载开发目录后递增，供详情视图刷新列定义。
    revision: Arc<std::sync::atomic::AtomicU64>,
    /// 生命周期事件钩子总线（有界队列 + 后台分发线程）。
    hooks: Arc<crate::plugin_hooks::HookBus>,
}

/// 插件声明的自定义列（附带来源插件信息）。
#[derive(Clone, Debug)]
pub(crate) struct PluginColumnContribution {
    /// 来源插件 ID。
    pub(crate) plugin_id: String,
    /// 来源插件版本。
    pub(crate) plugin_version: String,
    /// 清单中的列贡献。
    pub(crate) column: arke_plugins::manifest::ColumnContribution,
}

impl PluginColumnContribution {
    /// 该列在列顺序 / 列宽设置中的键。
    pub(crate) fn key(&self) -> crate::prefs::ColKey {
        crate::prefs::ColKey::Plugin {
            plugin_id: self.plugin_id.clone(),
            column_id: self.column.id.clone(),
        }
    }
}

/// 插件声明的状态徽章（附带来源插件信息）。
#[derive(Clone, Debug)]
pub(crate) struct PluginBadgeContribution {
    /// 来源插件 ID。
    pub(crate) plugin_id: String,
    /// 来源插件版本。
    pub(crate) plugin_version: String,
    /// 清单中的徽章贡献。
    pub(crate) badge: arke_plugins::manifest::BadgeContribution,
}

/// 插件声明的属性元数据贡献（附带来源插件信息）。
#[derive(Clone, Debug)]
pub(crate) struct PluginPropertiesContribution {
    /// 来源插件 ID。
    pub(crate) plugin_id: String,
    /// 来源插件显示名。
    pub(crate) plugin_name: String,
    /// 清单中的属性贡献。
    pub(crate) properties: arke_plugins::manifest::PropertiesContribution,
}

/// 插件声明的搜索提供者（附带来源插件信息）。
#[derive(Clone, Debug)]
pub(crate) struct PluginSearchProviderContribution {
    /// 来源插件 ID。
    pub(crate) plugin_id: String,
    /// 来源插件显示名。
    pub(crate) plugin_name: String,
    /// 清单中的搜索提供者贡献。
    pub(crate) provider: SearchProviderContribution,
}

/// 插件声明的命令面板命令（附带来源插件信息）。
#[derive(Clone, Debug)]
pub(crate) struct PluginCommandContribution {
    /// 来源插件 ID。
    pub(crate) plugin_id: String,
    /// 来源插件显示名。
    pub(crate) plugin_name: String,
    /// 清单中的命令贡献。
    pub(crate) command: CommandContribution,
}

impl PluginCommandContribution {
    /// 命令面板与快捷键页的显示名。
    pub(crate) fn label(&self) -> String {
        let label = self.command.label().trim();
        if label.is_empty() || label == self.command.id() {
            self.command.id().to_owned()
        } else {
            label.to_owned()
        }
    }
}

/// 插件声明的目录过滤器（附带来源插件信息）。
#[derive(Clone, Debug)]
pub(crate) struct PluginFilterContribution {
    /// 来源插件 ID。
    pub(crate) plugin_id: String,
    /// 来源插件显示名。
    pub(crate) plugin_name: String,
    /// 清单中的过滤器贡献。
    pub(crate) filter: FilterContribution,
}

impl PluginFilterContribution {
    /// 过滤器芯片的稳定键：`plugin:<plugin_id>:<filter_id>`。
    pub(crate) fn stable_id(&self) -> String {
        format!("plugin:{}:{}", self.plugin_id, self.filter.id)
    }
}

/// 插件声明的文本抽取器（附带来源插件信息）。
#[derive(Clone, Debug)]
pub(crate) struct PluginTextExtractorContribution {
    /// 来源插件 ID。
    pub(crate) plugin_id: String,
    /// 来源插件显示名。
    pub(crate) plugin_name: String,
    /// 清单中的抽取器贡献。
    pub(crate) extractor: TextExtractorContribution,
}

/// 插件声明的侧边面板贡献（附带来源插件信息）。
#[derive(Clone, Debug)]
pub(crate) struct PluginUiContribution {
    /// 来源插件 ID。
    pub(crate) plugin_id: String,
    /// 来源插件显示名。
    pub(crate) plugin_name: String,
    /// 清单中的面板贡献。
    pub(crate) ui: arke_plugins::manifest::UiContribution,
}

/// 当前启用插件声明的全部扩展点快照。
#[derive(Clone, Debug, Default)]
pub(crate) struct PluginContributions {
    /// 自定义列。
    pub(crate) columns: Vec<PluginColumnContribution>,
    /// 状态徽章。
    pub(crate) badges: Vec<PluginBadgeContribution>,
    /// 属性元数据。
    pub(crate) properties: Vec<PluginPropertiesContribution>,
    /// 搜索提供者。
    pub(crate) providers: Vec<PluginSearchProviderContribution>,
    /// 命令面板命令。
    pub(crate) commands: Vec<PluginCommandContribution>,
    /// 目录过滤器。
    pub(crate) filters: Vec<PluginFilterContribution>,
    /// 文本抽取器。
    pub(crate) extractors: Vec<PluginTextExtractorContribution>,
    /// 侧边面板。
    pub(crate) ui: Vec<PluginUiContribution>,
}

impl gpui::Global for PluginService {}

impl PluginService {
    /// 以插件根目录初始化全局服务；`root` 为 `None`（基准测试）时跳过。
    pub(crate) fn init(root: Option<PathBuf>, cx: &mut App) {
        let Some(root) = root else {
            return;
        };
        let store = match PluginStore::open(root.clone(), Some(Arc::new(|| {
            crate::update::is_replacing()
        }))) {
            Ok(store) => Arc::new(store),
            Err(err) => {
                log::warn!("opening the plugin store {}: {err}", root.display());
                return;
            }
        };
        let engine = match PluginEngine::new(&RuntimeConfig::default()) {
            Ok(engine) => Arc::new(engine),
            Err(err) => {
                log::warn!("creating the plugin engine: {err}");
                return;
            }
        };
        let loader = Arc::new(LocalPluginLoader::new(
            Arc::clone(&engine),
            root.join("data"),
            RuntimeConfig::default().circuit_threshold,
            RuntimeConfig::default().circuit_retry_after,
        ));
        let cache_dir = root.join("cache").join("registries");
        let client = Arc::new(RegistryClient::new(Arc::new(WinHttpClient), cache_dir));
        let hooks =
            crate::plugin_hooks::HookBus::start(Arc::clone(&store), Arc::clone(&loader));
        let service = Self {
            store,
            client,
            loader,
            progress: Arc::new(DownloadState::new()),
            market: Arc::new(RwLock::new(Vec::new())),
            market_errors: Arc::new(RwLock::new(Vec::new())),
            actions: Arc::new(RwLock::new(Vec::new())),
            revision: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            hooks,
        };
        cx.set_global(service.clone());
        // 启动钩子：服务就绪后立即异步投递（插件在分发线程按需加载）。
        service.emit_hook("on_startup", serde_json::json!({}));
    }

    /// 读取全局服务（未初始化时返回 `None`，例如基准测试）。
    pub(crate) fn global(cx: &App) -> Option<Self> {
        cx.try_global::<Self>().cloned()
    }

    /// 本地插件商店（仅测试用于打包装入与启停）。
    #[cfg(test)]
    pub(crate) fn store(&self) -> &PluginStore {
        &self.store
    }

    /// 官方源 + 设置里启用的第三方源，按展示顺序返回（官方源绑定内置公钥）。
    pub(crate) fn sources(settings: &Settings) -> Vec<Source> {
        let keys = crate::update_sig::keys();
        let mut out = vec![Source::official(&keys)];
        for source in settings.plugin_sources.iter().filter(|s| s.enabled) {
            out.push(Source::third_party(
                source.name.clone(),
                source.base_url.clone(),
                source.public_keys.clone(),
            ));
        }
        out
    }

    /// 已安装插件列表（按 ID 升序）。
    pub(crate) fn installed(&self) -> Vec<InstalledPlugin> {
        self.store.installed_all().unwrap_or_default()
    }

    /// 市场插件列表（后台刷新结果，可能为空）。
    pub(crate) fn market(&self) -> Vec<MarketEntry> {
        self.market.read().clone()
    }

    /// 上次刷新市场时各源的失败原因（成功时为空）。
    pub(crate) fn market_errors(&self) -> Vec<String> {
        self.market_errors.read().clone()
    }

    /// 某插件的下载进度；未在下载时返回 `None`。
    pub(crate) fn progress(&self, id: &str) -> Option<PluginProgress> {
        self.progress.snapshot(id)
    }

    /// 请求取消某插件的下载。
    pub(crate) fn cancel(&self, id: &str) {
        self.progress.cancel(id);
    }

    /// 拉取所有启用源的索引并把市场缓存合并写入 `market`（后台线程调用）。
    ///
    /// 同一 ID 出现在多个源时按 `sources` 顺序取第一个；失败源的错误被保存供 UI 展示。
    pub(crate) fn refresh_market_blocking(&self, sources: &[Source]) {
        let mut merged: Vec<MarketEntry> = Vec::new();
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut errors = Vec::new();
        for source in sources {
            match self.client.fetch_index(source) {
                Ok(fetched) => {
                    if fetched.from_cache {
                        let label = if source.name.is_empty() {
                            rust_i18n::t!("plugins.source_official_name").into_owned()
                        } else {
                            source.name.clone()
                        };
                        errors.push(
                            rust_i18n::t!("plugins.cache_fallback", source = label).into_owned(),
                        );
                    }
                    for plugin in fetched.index.plugins {
                        if seen.insert(plugin.id.clone()) {
                            merged.push(MarketEntry {
                                plugin,
                                source: source.clone(),
                            });
                        }
                    }
                }
                Err(err) => errors.push(err.to_string()),
            }
        }
        merged.sort_by(|a, b| a.plugin.id.cmp(&b.plugin.id));
        *self.market.write() = merged;
        *self.market_errors.write() = errors;
    }

    /// 下载、验签并解压 `version` 的插件包，返回待权限确认的暂存包（后台线程调用）。
    ///
    /// 取消或任意一步失败都会清理进度状态；验签失败的包不会被解压或写入 `installed/`。
    pub(crate) fn prepare_install_blocking(
        &self,
        id: &str,
        version: &RegistryVersion,
        source: &Source,
    ) -> PluginResult<PreparedInstall> {
        let result = self.prepare_install_inner(id, version, source);
        self.progress.clear(id);
        result
    }

    fn prepare_install_inner(
        &self,
        id: &str,
        version: &RegistryVersion,
        source: &Source,
    ) -> PluginResult<PreparedInstall> {
        let part = self
            .store
            .root()
            .join("cache")
            .join("downloads")
            .join(format!("{id}-{}.part", version.version));
        if let Some(parent) = part.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let cancel = self.progress.cancel_flag(id);
        self.progress.set(id, 0, version.size);
        self.client
            .download_package(source, id, version, &part, &mut |done, total| {
                self.progress.set(id, done, total.unwrap_or(version.size));
                !cancel.load(Ordering::Relaxed)
            })?;
        let bytes = std::fs::read(&part)?;
        let signature = self.client.package_signature(source, id, version)?;
        self.client
            .verify_package(source, id, version, &bytes, &signature)?;
        let staged = self.store.stage_package(&bytes)?;
        if staged.id != id || staged.version != version.version {
            return Err(PluginError::Integrity(format!(
                "\u{5305}\u{5185}\u{6e05}\u{5355}\u{4e0e}\u{7d22}\u{5f15}\u{4e0d}\u{4e00}\u{81f4}\u{ff1a}\u{671f}\u{671b} {id}@{}\u{ff0c}\u{5b9e}\u{9645} {}@{}",
                version.version, staged.id, staged.version
            )));
        }
        // 下载完成且通过验签：`.part` 已被消费，不再续传。
        let _ = std::fs::remove_file(&part);
        let new_permissions = self.store.permission_delta(id, &staged.manifest);
        Ok(PreparedInstall {
            staged,
            new_permissions,
            source: source.source,
            source_url: source.base_url.clone(),
        })
    }

    /// 读取一个离线 `.xarke-plugin` 并解压为待确认的暂存包（本地侧载，未签名）。
    pub(crate) fn prepare_local_zip_blocking(&self, path: &Path) -> PluginResult<PreparedInstall> {
        let bytes = std::fs::read(path)?;
        let staged = self.store.stage_package(&bytes)?;
        let new_permissions = self.store.permission_delta(&staged.id, &staged.manifest);
        Ok(PreparedInstall {
            staged,
            new_permissions,
            source: PluginSource::Local,
            source_url: String::new(),
        })
    }

    /// 把已暂存的包事务性落盘（调用方完成权限确认后调用）。
    pub(crate) fn finish_install(&self, prepared: PreparedInstall) -> PluginResult<InstalledPlugin> {
        let PreparedInstall {
            staged,
            source,
            source_url,
            ..
        } = prepared;
        let id = staged.id.clone();
        let result = self
            .store
            .with_install_lock(&id, || self.store.install(staged, source, &source_url));
        if result.is_ok() {
            self.bump_revision();
        }
        result
    }

    /// 卸载插件；`keep_data` 为 `true` 时保留 `data/<id>` 私有数据。
    pub(crate) fn uninstall_blocking(&self, id: &str, keep_data: bool) -> PluginResult<()> {
        let result = self.store.uninstall(id, keep_data);
        if result.is_ok() {
            self.bump_revision();
        }
        result
    }

    /// 回滚到上一版本。
    pub(crate) fn rollback_blocking(&self, id: &str) -> PluginResult<InstalledPlugin> {
        let result = self.store.rollback(id);
        if result.is_ok() {
            self.bump_revision();
        }
        result
    }

    /// 贡献点快照修订号（变化时详情视图 / 属性卡片需要重新读取插件声明）。
    pub(crate) fn revision(&self) -> u64 {
        self.revision.load(Ordering::Relaxed)
    }

    /// 递增贡献点修订号（清单安装 / 卸载 / 启停后调用，使详情视图刷新插件列定义）。
    pub(crate) fn bump_revision(&self) {
        self.revision.fetch_add(1, Ordering::Relaxed);
    }

    /// 异步投递一个生命周期事件（非阻塞入队；高频事件做 100ms 尾节流合并）。
    pub(crate) fn emit_hook(&self, event: &str, data: serde_json::Value) {
        self.hooks.emit(event, data);
    }

    /// 已尝试的钩子投递记录（测试观察用）。
    #[cfg(test)]
    pub(crate) fn hook_deliveries(&self) -> Vec<crate::plugin_hooks::HookDelivery> {
        self.hooks.deliveries()
    }

    /// 当前钩子队列中待分发事件数。
    #[cfg(test)]
    pub(crate) fn hook_queue_len(&self) -> usize {
        self.hooks.queue_len()
    }

    /// 启用或禁用已安装插件（成功后刷新贡献点修订号）。
    pub(crate) fn set_enabled(&self, id: &str, enabled: bool) -> PluginResult<()> {
        let result = self.store.set_enabled(id, enabled);
        if result.is_ok() {
            self.bump_revision();
        }
        result
    }

    /// 读取当前启用插件的列 / 徽章 / 属性元数据贡献快照。
    pub(crate) fn contributions(&self) -> PluginContributions {
        let mut out = PluginContributions::default();
        for record in self.installed() {
            if !record.enabled {
                continue;
            }
            let Some(manifest) = self.manifest_of(&record) else {
                continue;
            };
            let plugin_id = manifest.plugin.id.clone();
            let plugin_name = manifest.plugin.name.clone();
            let plugin_version = manifest.plugin.version.clone();
            for column in manifest.contributions.columns {
                out.columns.push(PluginColumnContribution {
                    plugin_id: plugin_id.clone(),
                    plugin_version: plugin_version.clone(),
                    column,
                });
            }
            for badge in manifest.contributions.badges {
                out.badges.push(PluginBadgeContribution {
                    plugin_id: plugin_id.clone(),
                    plugin_version: plugin_version.clone(),
                    badge,
                });
            }
            if let Some(properties) = manifest.contributions.properties {
                out.properties.push(PluginPropertiesContribution {
                    plugin_id: plugin_id.clone(),
                    plugin_name: plugin_name.clone(),
                    properties,
                });
            }
            if let Some(search) = manifest.contributions.search {
                for provider in search.providers {
                    out.providers.push(PluginSearchProviderContribution {
                        plugin_id: plugin_id.clone(),
                        plugin_name: plugin_name.clone(),
                        provider,
                    });
                }
                for command in search.commands {
                    out.commands.push(PluginCommandContribution {
                        plugin_id: plugin_id.clone(),
                        plugin_name: plugin_name.clone(),
                        command,
                    });
                }
            }
            for filter in manifest.contributions.filters {
                out.filters.push(PluginFilterContribution {
                    plugin_id: plugin_id.clone(),
                    plugin_name: plugin_name.clone(),
                    filter,
                });
            }
            for extractor in manifest.contributions.text_extractors {
                out.extractors.push(PluginTextExtractorContribution {
                    plugin_id: plugin_id.clone(),
                    plugin_name: plugin_name.clone(),
                    extractor,
                });
            }
            for ui in manifest.contributions.ui {
                out.ui.push(PluginUiContribution {
                    plugin_id: plugin_id.clone(),
                    plugin_name: plugin_name.clone(),
                    ui,
                });
            }
        }
        out
    }

    /// 后台调用侧边面板的 `render-panel`（2 秒超时、可取消，返回值已通过安全校验）。
    pub(crate) fn render_panel_blocking(
        &self,
        plugin_id: &str,
        panel_id: &str,
        ctx_json: &str,
        timeout: Duration,
        cancel: &Arc<AtomicBool>,
    ) -> PluginResult<arke_plugins::ui::UiResponse> {
        let plugin = self.load_for_call(plugin_id)?;
        let cap = self.capability_for(plugin_id, std::iter::empty());
        plugin.render_panel(panel_id, ctx_json, &cap, timeout, Some(cancel))
    }

    /// 后台调用侧边面板的 `handle-event`（2 秒超时、可取消，返回值已通过安全校验）。
    pub(crate) fn handle_panel_event_blocking(
        &self,
        plugin_id: &str,
        panel_id: &str,
        event_json: &str,
        timeout: Duration,
        cancel: &Arc<AtomicBool>,
    ) -> PluginResult<arke_plugins::ui::UiResponse> {
        let plugin = self.load_for_call(plugin_id)?;
        let cap = self.capability_for(plugin_id, std::iter::empty());
        plugin.handle_event(panel_id, event_json, &cap, timeout, Some(cancel))
    }

    /// 后台执行结构化搜索查询（`query-hits`）；`provider_id` 作为 WIT `scope` 传给插件。
    pub(crate) fn query_hits_blocking(
        &self,
        plugin_id: &str,
        provider_id: Option<&str>,
        text: &str,
        timeout: Duration,
        cancel: &Arc<AtomicBool>,
    ) -> PluginResult<Vec<SearchHit>> {
        let plugin = self.load_for_call(plugin_id)?;
        let cap = self.capability_for(plugin_id, std::iter::empty());
        plugin.query_hits(text, provider_id, &cap, timeout, Some(cancel))
    }

    /// 后台带上下文执行插件命令（`run-command-context`，缺失时回退旧 `run-command`）。
    pub(crate) fn run_search_command_blocking(
        &self,
        plugin_id: &str,
        command_id: &str,
        dir: &str,
        selected: &[String],
        surface: &str,
        timeout: Duration,
        cancel: &Arc<AtomicBool>,
    ) -> PluginResult<String> {
        let plugin = self.load_for_call(plugin_id)?;
        let mut paths: Vec<PathBuf> = Vec::with_capacity(selected.len() + 1);
        if !dir.is_empty() {
            paths.push(PathBuf::from(dir));
        }
        paths.extend(selected.iter().map(PathBuf::from));
        let cap = self.capability_for(
            plugin_id,
            paths.iter().map(PathBuf::as_path),
        );
        match plugin.run_command_context(command_id, dir, selected, surface, &cap, timeout, Some(cancel)) {
            Err(PluginError::MissingExport(_)) => {
                plugin.run_command(command_id, &cap, timeout, Some(cancel))?;
                Ok(String::new())
            }
            other => other,
        }
    }

    /// 后台批量求值目录过滤器（`match-filter`）。
    pub(crate) fn match_filter_blocking(
        &self,
        plugin_id: &str,
        files: &[FileRef],
        timeout: Duration,
        cancel: &Arc<AtomicBool>,
    ) -> PluginResult<Vec<bool>> {
        let plugin = self.load_for_call(plugin_id)?;
        let cap = self.capability_for(plugin_id, files.iter().map(|f| Path::new(&f.path)));
        plugin.match_filter_batch(files, &cap, timeout, Some(cancel))
    }

    /// 后台调用文本抽取器（`extract-text`）。
    pub(crate) fn extract_text_blocking(
        &self,
        plugin_id: &str,
        file: &FileRef,
        timeout: Duration,
        cancel: &Arc<AtomicBool>,
    ) -> PluginResult<String> {
        let plugin = self.load_for_call(plugin_id)?;
        let cap = self.capability_for(plugin_id, std::iter::once(Path::new(&file.path)));
        plugin.extract_text(file, &cap, timeout, Some(cancel))
    }

    /// 后台批量求值插件列 / 徽章单元格（`evaluate-cells`）。
    pub(crate) fn evaluate_cells_blocking(
        &self,
        plugin_id: &str,
        files: &[FileRef],
        col_ids: &[String],
        timeout: Duration,
        cancel: Arc<AtomicBool>,
    ) -> PluginResult<Vec<Vec<arke_plugins::CellValue>>> {
        let plugin = self.load_for_call(plugin_id)?;
        let cap = self.capability_for(plugin_id, files.iter().map(|f| Path::new(&f.path)));
        plugin.evaluate_cells(files, col_ids, &cap, timeout, Some(&cancel))
    }

    /// 后台查询单文件的插件属性元数据（`get-properties`）。
    pub(crate) fn get_properties_blocking(
        &self,
        plugin_id: &str,
        file: &FileRef,
        timeout: Duration,
        cancel: Arc<AtomicBool>,
    ) -> PluginResult<Vec<(String, String)>> {
        let plugin = self.load_for_call(plugin_id)?;
        let cap = self.capability_for(plugin_id, std::iter::once(Path::new(&file.path)));
        plugin.get_properties(file, &cap, timeout, Some(&cancel))
    }

    /// 读取某已安装插件当前激活版本的清单（本地开发目录读 `dev_dir`）。
    fn manifest_of(&self, record: &InstalledPlugin) -> Option<Manifest> {
        let dir = self.plugin_dir_of(record)?;
        let text = std::fs::read_to_string(dir.join(MANIFEST_FILE)).ok()?;
        Manifest::from_toml_str(&text).ok()
    }

    /// 已安装插件的内容目录（开发挂载目录优先，否则为激活版本目录）。
    pub(crate) fn plugin_dir_of(&self, record: &InstalledPlugin) -> Option<PathBuf> {
        if let Some(dev) = &record.dev_dir {
            Some(dev.clone())
        } else {
            self.store.plugin_dir(&record.id)
        }
    }

    /// 读取已安装插件的清单（解析失败或插件未安装返回 `None`）。
    pub(crate) fn manifest_for(&self, record: &InstalledPlugin) -> Option<Manifest> {
        self.manifest_of(record)
    }

    /// 当前选中项可用的插件动作（纯清单匹配，不开 WASM）。
    ///
    /// 结果同时存入快照供菜单的 `PluginAction(ix)` 回查；`hidden` 中的
    /// `plugin:<id>:<action>` 隐藏键与 `Settings::menu_hidden` 一样生效。
    pub(crate) fn matching_actions(
        &self,
        selection: &[SelectionItem],
        hidden: &[String],
    ) -> Vec<PluginActionRef> {
        let mut out = Vec::new();
        for record in self.installed() {
            if !record.enabled {
                continue;
            }
            let Some(manifest) = self.manifest_of(&record) else {
                continue;
            };
            for (action_id, action) in arke_plugins::matching_actions(&manifest, selection) {
                let key = format!("plugin:{}:{action_id}", manifest.plugin.id);
                if hidden.iter().any(|h| h == &key) {
                    continue;
                }
                out.push(PluginActionRef {
                    plugin_id: manifest.plugin.id.clone(),
                    action_id: action_id.to_owned(),
                    label: action.label.clone(),
                    group: action.group.clone(),
                });
            }
        }
        self.actions.write().clone_from(&out);
        out
    }

    /// 按最近一次 [`Self::matching_actions`] 的下标回查动作。
    pub(crate) fn action_at(&self, index: usize) -> Option<PluginActionRef> {
        self.actions.read().get(index).cloned()
    }

    /// 读取某插件某动作的（label、表单 schema），用于打开声明式表单弹窗或直接执行。
    pub(crate) fn action_definition(
        &self,
        plugin_id: &str,
        action_id: &str,
    ) -> Option<(String, Vec<FormField>)> {
        let record = self.store.installed(plugin_id).ok()??;
        let manifest = self.manifest_of(&record)?;
        let action = manifest.contributions.actions.get(action_id)?;
        Some((action.label.clone(), action.form.clone()))
    }

    /// 构造一次插件动作调用的能力范围：按清单权限授予选中文件读写与同目录新建等。
    pub(crate) fn capability_for<'a>(
        &self,
        plugin_id: &str,
        files: impl IntoIterator<Item = &'a Path>,
    ) -> ScopedCap {
        let manifest = self
            .store
            .installed(plugin_id)
            .ok()
            .flatten()
            .and_then(|record| self.manifest_of(&record));
        let Some(manifest) = manifest else {
            return ScopedCap::default();
        };
        let mut cap = ScopedCap::from_permissions(&manifest.permissions);
        let canonical: Vec<PathBuf> = files
            .into_iter()
            .filter_map(|path| std::fs::canonicalize(path).ok())
            .collect();
        if manifest.permissions.fs_read_selected {
            cap.fs_read.clone_from(&canonical);
        }
        if manifest.permissions.fs_write_selected {
            cap.fs_write = canonical;
        }
        cap
    }

    /// 为一次动作/预览调用编译并加载插件组件（启用态二次校验，引擎内按字节缓存）。
    pub(crate) fn load_for_call(&self, id: &str) -> PluginResult<Arc<LoadedPlugin>> {
        let record = self.store.installed(id)?.ok_or_else(|| {
            PluginError::InvalidId(format!(
                "\u{672a}\u{5b89}\u{88c5}\u{7684}\u{63d2}\u{4ef6} `{id}`"
            ))
        })?;
        if !record.enabled {
            return Err(PluginError::PermissionDenied(format!(
                "\u{63d2}\u{4ef6} `{id}` \u{5df2}\u{7981}\u{7528}"
            )));
        }
        if let Some(manifest) = self.manifest_of(&record)
            && manifest.is_data_only()
        {
            return Err(PluginError::InvalidComponent(format!(
                "\u{7eaf}\u{6570}\u{636e}\u{63d2}\u{4ef6} `{id}` \u{6ca1}\u{6709}\u{53ef}\u{6267}\u{884c}\u{7ec4}\u{4ef6}"
            )));
        }
        let dir = self.plugin_dir_of(&record).ok_or_else(|| {
            PluginError::State(format!(
                "\u{63d2}\u{4ef6} `{id}` \u{7f3a}\u{5c11}\u{6fc0}\u{6d3b}\u{7248}\u{672c}\u{76ee}\u{5f55}"
            ))
        })?;
        self.loader.load_plugin_dir(&dir).map(Arc::new)
    }

    /// 后台执行一个插件动作：加载组件 → 调 WASM `run-action`。
    pub(crate) fn run_action_blocking(
        &self,
        plugin_id: &str,
        action_id: &str,
        files: &[FileRef],
        form: &[(String, String)],
        cap: &ScopedCap,
        timeout: Duration,
        cancel: &Arc<AtomicBool>,
    ) -> PluginResult<String> {
        let plugin = self.load_for_call(plugin_id)?;
        plugin.run_action(action_id, files, form, cap, timeout, Some(cancel))
    }

    /// 为文件寻找插件预览提供者：`(插件 ID, 编译后的插件, 是否 override, 能力范围)`。
    ///
    /// 优先返回声明了 `priority = "override"` 的匹配插件；否则返回第一个匹配的
    /// `fallback` 插件（由预览管道在原生无结果时兜底）。
    pub(crate) fn preview_provider_for(
        &self,
        path: &Path,
    ) -> Option<(String, Arc<LoadedPlugin>, bool, ScopedCap)> {
        let extension = arke_plugins::ext::extension_of(path);
        let mut fallback: Option<(String, Arc<LoadedPlugin>, ScopedCap)> = None;
        for record in self.installed() {
            if !record.enabled {
                continue;
            }
            let Some(manifest) = self.manifest_of(&record) else {
                continue;
            };
            let Some(preview) = &manifest.contributions.preview else {
                continue;
            };
            if !arke_plugins::ext::preview_matches(preview, extension.as_deref()) {
                continue;
            }
            let is_override =
                preview.priority == arke_plugins::manifest::PreviewPriority::Override;
            if !is_override && fallback.is_some() {
                continue;
            }
            let Ok(plugin) = self.load_for_call(&record.id) else {
                continue;
            };
            let cap = self.capability_for(&record.id, std::iter::once(path));
            if is_override {
                return Some((record.id, plugin, true, cap));
            }
            fallback = Some((record.id, plugin, cap));
        }
        fallback.map(|(id, plugin, cap)| (id, plugin, false, cap))
    }

    /// 挂载本地开发目录（开发者模式）：校验 `plugin.toml` 与 `plugin.wasm` 后登记为本地插件。
    ///
    /// 纯数据插件（主题 / 图标包）不需要 `plugin.wasm`，但会先校验对应资产可解析。
    pub(crate) fn register_dev_dir_blocking(&self, dir: &Path) -> PluginResult<InstalledPlugin> {
        let text = std::fs::read_to_string(dir.join(MANIFEST_FILE))?;
        let manifest = arke_plugins::manifest::Manifest::from_toml_str(&text)?;
        if manifest.is_data_only() {
            match manifest.kind() {
                arke_plugins::manifest::PluginKind::Theme => {
                    arke_plugins::load_theme_package(dir)?;
                }
                arke_plugins::manifest::PluginKind::IconPack => {
                    arke_plugins::load_icon_pack(dir)?;
                }
                arke_plugins::manifest::PluginKind::Logic => {}
            }
        } else if !dir.join(WASM_FILE).is_file() {
            return Err(PluginError::InvalidComponent(format!(
                "`{}` \u{7f3a}\u{5931}",
                dir.join(WASM_FILE).display()
            )));
        }
        self.store.register_dev(dir, &manifest)?;
        self.bump_revision();
        self.store.installed(&manifest.plugin.id)?.ok_or_else(|| {
            PluginError::State(
                "\u{767b}\u{8bb0}\u{672c}\u{5730}\u{5f00}\u{53d1}\u{63d2}\u{4ef6}\u{540e}\u{65e0}\u{6cd5}\u{8bfb}\u{53d6}\u{72b6}\u{6001}"
                    .to_owned(),
            )
        })
    }

    /// 直接写入市场缓存（tests）。
    #[cfg(test)]
    pub(crate) fn set_market_for_test(&self, entries: Vec<MarketEntry>) {
        *self.market.write() = entries;
    }
}

/// 已安装插件的来源标记（供设置页徽标使用）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InstalledOrigin {
    Official,
    ThirdParty,
    Local,
}

/// 依据来源信任层级取回 UI 标记。
pub(crate) const fn origin_of(source: PluginSource) -> InstalledOrigin {
    match source {
        PluginSource::Official => InstalledOrigin::Official,
        PluginSource::ThirdParty => InstalledOrigin::ThirdParty,
        PluginSource::Local => InstalledOrigin::Local,
    }
}
