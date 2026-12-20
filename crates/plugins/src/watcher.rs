//! 本地插件目录扫描、加载与热重载。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::Duration;

use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};

use crate::error::{PluginError, PluginResult};
use crate::manifest::Manifest;
use crate::runtime::{LoadedPlugin, PluginEngine};

/// 本地插件目录中的清单文件名。
pub const MANIFEST_FILE: &str = "plugin.toml";
/// 本地插件目录中的组件文件名。
pub const WASM_FILE: &str = "plugin.wasm";

/// 本地插件加载器：扫描目录、校验路径、编译组件并生成 [`LoadedPlugin`]。
#[derive(Debug)]
pub struct LocalPluginLoader {
    engine: Arc<PluginEngine>,
    data_root: PathBuf,
    circuit_threshold: u32,
    circuit_retry_after: Duration,
}

impl LocalPluginLoader {
    /// 构造本地加载器。
    ///
    /// `data_root` 是插件私有数据目录的根；每个插件在 `data_root/<id>` 下
    /// 拥有独立目录，加载时自动创建。
    #[must_use]
    pub const fn new(
        engine: Arc<PluginEngine>,
        data_root: PathBuf,
        circuit_threshold: u32,
        circuit_retry_after: Duration,
    ) -> Self {
        Self {
            engine,
            data_root,
            circuit_threshold,
            circuit_retry_after,
        }
    }

    /// 从单个插件目录加载（`plugin.toml` + `plugin.wasm`）。
    pub fn load_plugin_dir(&self, dir: &Path) -> PluginResult<LoadedPlugin> {
        let manifest_path = dir.join(MANIFEST_FILE);
        let wasm_path = dir.join(WASM_FILE);

        let manifest_text = std::fs::read_to_string(&manifest_path).map_err(|e| {
            PluginError::Manifest(format!("读取 `{}` 失败：{e}", manifest_path.display()))
        })?;
        let manifest = Manifest::from_toml_str(&manifest_text)?;

        // 防御性校验：组件文件必须确实位于插件目录内（含符号链接解析）。
        let wasm_canonical = wasm_path
            .canonicalize()
            .map_err(|e| PluginError::InvalidComponent(format!("`{}` 不可访问：{e}", wasm_path.display())))?;
        let dir_canonical = dir
            .canonicalize()
            .map_err(PluginError::Io)?;
        if !wasm_canonical.starts_with(&dir_canonical) {
            return Err(PluginError::InvalidComponent(format!(
                "组件文件 `{}` 逃逸出插件目录",
                wasm_canonical.display()
            )));
        }
        if !wasm_canonical.is_file() {
            return Err(PluginError::InvalidComponent(format!(
                "`{}` 不是常规文件",
                wasm_path.display()
            )));
        }

        let wasm_bytes = std::fs::read(&wasm_canonical)
            .map_err(|e| PluginError::InvalidComponent(format!("读取 `{}` 失败：{e}", wasm_path.display())))?;
        let component = self.engine.compile(&wasm_bytes)?;

        let data_dir = self.data_dir_for(&manifest);
        std::fs::create_dir_all(&data_dir)?;

        Ok(LoadedPlugin::new(
            manifest,
            component,
            data_dir,
            wasm_canonical,
            Arc::clone(&self.engine),
            self.circuit_threshold,
            self.circuit_retry_after,
        ))
    }

    /// 扫描 `installed_root` 下的所有一级子目录并加载其中的插件。
    ///
    /// 目录不存在时返回空列表；无法加载的目录会返回错误（不静默跳过）。
    pub fn load_all(&self, installed_root: &Path) -> PluginResult<Vec<LoadedPlugin>> {
        let mut plugins = Vec::new();
        for dir in Self::plugin_dirs(installed_root)? {
            plugins.push(self.load_plugin_dir(&dir)?);
        }
        Ok(plugins)
    }

    /// 故障隔离地批量扫描并加载插件。
    ///
    /// 单个损坏插件（清单非法、组件缺失、路径穿越等）不会阻断其余健康插件；
    /// 返回成功加载的插件列表，以及 `(插件目录, 错误)` 的失败列表。
    pub fn load_all_isolated(
        &self,
        installed_root: &Path,
    ) -> (Vec<LoadedPlugin>, Vec<(PathBuf, PluginError)>) {
        let dirs = match Self::plugin_dirs(installed_root) {
            Ok(dirs) => dirs,
            Err(e) => return (Vec::new(), vec![(installed_root.to_path_buf(), e)]),
        };
        let mut plugins = Vec::new();
        let mut failures = Vec::new();
        for dir in dirs {
            match self.load_plugin_dir(&dir) {
                Ok(plugin) => plugins.push(plugin),
                Err(e) => failures.push((dir, e)),
            }
        }
        (plugins, failures)
    }

    /// 枚举 `installed_root` 下的一级子目录（排序后）。
    fn plugin_dirs(installed_root: &Path) -> PluginResult<Vec<PathBuf>> {
        if !installed_root.is_dir() {
            return Ok(Vec::new());
        }
        let mut dirs: Vec<PathBuf> = std::fs::read_dir(installed_root)?
            .map(|entry| entry.map(|e| e.path()))
            .collect::<std::io::Result<_>>()?;
        dirs.sort();
        Ok(dirs.into_iter().filter(|p| p.is_dir()).collect())
    }

    /// 计算插件私有数据目录：`data_root/<插件 id>`。
    fn data_dir_for(&self, manifest: &Manifest) -> PathBuf {
        // 清单 ID 已在解析时通过反域名校验，不含路径分隔符或 `..`。
        self.data_root.join(&manifest.plugin.id)
    }
}

/// 本地插件目录热重载监听器，基于 `notify` 文件系统事件。
#[derive(Debug)]
pub struct HotWatcher {
    // 持有底层监听器句柄以维持其生命周期；监听器被 drop 后即停止回调。
    _watcher: RecommendedWatcher,
    rx: Receiver<PluginResult<()>>,
}

impl HotWatcher {
    /// 创建监听器并开始监听指定目录（递归）。
    pub fn watch(dir: &Path) -> PluginResult<Self> {
        let (tx, rx) = mpsc::channel();
        let mut watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
            let mapped = res
                .map(|_| ())
                .map_err(|e| PluginError::Io(std::io::Error::other(e.to_string())));
            let _ = tx.send(mapped);
        })
        .map_err(|e| PluginError::Engine(format!("创建文件监听器失败：{e}")))?;
        watcher
            .watch(dir, RecursiveMode::Recursive)
            .map_err(|e| PluginError::Engine(format!("监听目录 `{}` 失败：{e}", dir.display())))?;
        Ok(Self {
            _watcher: watcher,
            rx,
        })
    }

    /// 阻塞等待下一次文件系统变更事件。
    ///
    /// `timeout` 到期仍无事件时返回 `Ok(false)`；收到事件返回 `Ok(true)`。
    pub fn wait(&self, timeout: Duration) -> PluginResult<bool> {
        match self.rx.recv_timeout(timeout) {
            Ok(Ok(())) => Ok(true),
            Ok(Err(e)) => Err(e),
            Err(RecvTimeoutError::Timeout) => Ok(false),
            Err(RecvTimeoutError::Disconnected) => Err(PluginError::Engine(
                "文件监听通道已断开".to_owned(),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::Permissions;
    use crate::runtime::RuntimeConfig;

    fn manifest_toml(id: &str) -> String {
        format!(
            r#"
[plugin]
id = "{id}"
name = "Sample"
version = "0.1.0"
api_version = "1"

[permissions]
storage = true
"#
        )
    }

    #[test]
    fn data_dir_is_confined_to_data_root() -> PluginResult<()> {
        let root = tempfile::tempdir()?;
        let engine = Arc::new(PluginEngine::new(&RuntimeConfig::default())?);
        let loader = LocalPluginLoader::new(engine, root.path().to_path_buf(), 3, Duration::ZERO);
        let manifest = Manifest::from_toml_str(&manifest_toml("com.arke.sample"))?;
        let data_dir = loader.data_dir_for(&manifest);
        assert!(data_dir.starts_with(root.path()));
        assert_eq!(data_dir.file_name().and_then(|s| s.to_str()), Some("com.arke.sample"));
        Ok(())
    }

    #[test]
    fn load_all_skips_missing_root() -> PluginResult<()> {
        let root = tempfile::tempdir()?;
        let engine = Arc::new(PluginEngine::new(&RuntimeConfig::default())?);
        let loader = LocalPluginLoader::new(engine, root.path().to_path_buf(), 3, Duration::ZERO);
        let missing = root.path().join("does-not-exist");
        assert!(loader.load_all(&missing)?.is_empty());
        Ok(())
    }

    #[test]
    fn manifest_permissions_parse_for_loader() -> PluginResult<()> {
        let manifest = Manifest::from_toml_str(&manifest_toml("com.arke.sample"))?;
        let permissions: Permissions = manifest.permissions;
        assert!(permissions.storage);
        Ok(())
    }
}
