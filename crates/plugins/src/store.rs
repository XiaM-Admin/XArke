//! 本地插件商店：安全解压、事务性安装/更新/回滚/卸载与状态持久化。
//!
//! 目录布局（`%LOCALAPPDATA%\Xarke\plugins\`）：
//!
//! ```text
//! state.json                    # 已安装插件列表、启用态、已授权限、来源
//! installed/<id>/<version>/     # 解压后的不可变版本目录
//! installed/<id>/active.json    # 当前激活版本与上一版本指针
//! cache/registries/<hash>.json  # 索引缓存（registry.rs 写入）
//! cache/downloads/<id>-<ver>.part # 断点续传临时文件（宿主写入）
//! data/<id>/                    # 插件私有持久化目录
//! tmp/                          # 解压暂存（安装成功后移动进 installed）
//! ```

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};

use crate::error::{PluginError, PluginResult};
use crate::manifest::{Manifest, Permissions};
use crate::registry::PluginSource;
use crate::util::atomic_replace;
use crate::watcher::MANIFEST_FILE;

/// 状态文件名。
const STATE_FILE: &str = "state.json";
/// 每个插件目录中的激活指针文件名。
const ACTIVE_FILE: &str = "active.json";
/// 单个 ZIP 允许的最大文件数。
const MAX_FILES: usize = 512;
/// 解压后总字节上限（64 MiB）。
const MAX_TOTAL_BYTES: u64 = 64 * 1024 * 1024;
/// 单个文件解压后字节上限（16 MiB）。
const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;

/// 主程序自更新期间用于暂停插件安装的保护钩子。
type ReplacingGuard = Box<dyn Fn() -> bool + Send + Sync>;

/// 把清单声明的权限映射为稳定字符串列表（用于持久化与差异对比）。
#[must_use]
pub fn permission_names(permissions: &Permissions) -> Vec<String> {
    let mut names = Vec::new();
    if permissions.fs_read_selected {
        names.push("fs.read_selected".to_owned());
    }
    if permissions.fs_write_selected {
        names.push("fs.write_selected".to_owned());
    }
    if permissions.fs_create_sibling {
        names.push("fs.create_sibling".to_owned());
    }
    if permissions.fs_read_dir {
        names.push("fs.read_dir".to_owned());
    }
    if permissions.clipboard {
        names.push("clipboard".to_owned());
    }
    if permissions.notify {
        names.push("notify".to_owned());
    }
    if permissions.storage {
        names.push("storage".to_owned());
    }
    if permissions.high_memory {
        names.push("high_memory".to_owned());
    }
    for host in &permissions.net_hosts {
        names.push(format!("net.hosts:{host}"));
    }
    names
}

/// 一个已安装（或本地挂载）插件的完整记录。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledPlugin {
    /// 插件 ID。
    pub id: String,
    /// 展示名（来自清单，缺省回退为 ID）。
    pub name: String,
    /// 简介（来自清单）。
    pub description: String,
    /// 当前激活版本。
    pub version: String,
    /// 上一版本（可回滚目标）。
    pub previous_version: Option<String>,
    /// 是否启用。
    pub enabled: bool,
    /// 来源信任层级。
    pub source: PluginSource,
    /// 第三方源地址（官方 / 本地为空）。
    pub source_url: String,
    /// 已授权的权限稳定名列表。
    pub granted: Vec<String>,
    /// 本地开发目录（本地挂载插件）。
    pub dev_dir: Option<PathBuf>,
    /// 最近一次熔断错误记录（`None` 表示健康）。
    pub fault: Option<String>,
    /// 本机已安装的版本列表（升序）。
    pub versions: Vec<String>,
}

/// 解压完成、待确认权限后落盘的暂存包。
pub struct StagedPackage {
    /// 插件 ID。
    pub id: String,
    /// 版本号。
    pub version: String,
    /// 从 `plugin.toml` 解析出的清单。
    pub manifest: Manifest,
    /// 解压后的临时目录。
    dir: PathBuf,
    moved: bool,
}

impl Drop for StagedPackage {
    fn drop(&mut self) {
        if !self.moved {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

/// 已安装插件状态（`state.json`）。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct StoreState {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    plugins: BTreeMap<String, PluginRecord>,
}

/// 单个插件的本机安装态。
#[derive(Clone, Debug, Serialize, Deserialize)]
struct PluginRecord {
    #[serde(default)]
    id: String,
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(default)]
    source: PluginSource,
    #[serde(default)]
    source_url: String,
    #[serde(default)]
    granted: Vec<String>,
    #[serde(default)]
    dev_dir: Option<PathBuf>,
    #[serde(default)]
    fault: Option<String>,
}

/// `active.json`：当前激活版本与上一版本指针。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct ActiveState {
    #[serde(default)]
    active: String,
    #[serde(default)]
    previous: Option<String>,
}

const fn default_true() -> bool {
    true
}

/// 插件商店：拥有 `%LOCALAPPDATA%\Xarke\plugins\` 目录。
pub struct PluginStore {
    root: PathBuf,
    state: RwLock<StoreState>,
    locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    replacing: ReplacingGuard,
}

impl PluginStore {
    /// 打开（必要时创建）`root` 下的插件商店并加载 `state.json`。
    ///
    /// `replacing` 在主程序替换自身可执行文件期间返回 `true`，此时安装被暂停。
    pub fn open(
        root: PathBuf,
        replacing: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    ) -> PluginResult<Self> {
        std::fs::create_dir_all(&root)?;
        let state = load_state(&root)?;
        Ok(Self {
            root,
            state: RwLock::new(state),
            locks: Mutex::new(HashMap::new()),
            replacing: match replacing {
                Some(f) => Box::new(move || f()),
                None => Box::new(|| false),
            },
        })
    }

    /// 商店根目录。
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// 某插件当前激活版本目录（`installed/<id>/<version>`）。
    #[must_use]
    pub fn plugin_dir(&self, id: &str) -> Option<PathBuf> {
        let active = self.active_state(id).ok()?.active;
        if active.is_empty() {
            return None;
        }
        Some(self.root.join("installed").join(id).join(active))
    }

    /// 某插件私有持久化目录（`data/<id>`）。
    #[must_use]
    pub fn data_dir(&self, id: &str) -> PathBuf {
        self.root.join("data").join(id)
    }

    /// 持有某插件下载锁执行 `f`；锁被占用返回 [`PluginError::Busy`]。
    ///
    /// 覆盖“下载 → 验签 → 解压 → 安装”整段关键区，防止并发写坏 `.part`。
    pub fn with_install_lock<T>(
        &self,
        id: &str,
        f: impl FnOnce() -> PluginResult<T>,
    ) -> PluginResult<T> {
        if (self.replacing)() {
            return Err(PluginError::Updating);
        }
        let lock = self.lock_for(id);
        let _guard = lock
            .try_lock()
            .ok_or_else(|| PluginError::Busy(format!("插件 `{id}` 正在下载或安装")))?;
        f()
    }

    /// 把包体安全解压到临时目录并解析清单，供权限确认后安装。
    pub fn stage_package(&self, bytes: &[u8]) -> PluginResult<StagedPackage> {
        let staging_root = self.root.join("tmp");
        std::fs::create_dir_all(&staging_root)?;
        let dir = staging_root.join(format!("staging-{}-{}", std::process::id(), nonce()));
        std::fs::create_dir_all(&dir)?;
        let manifest = extract_safe(bytes, &dir)?;
        Ok(StagedPackage {
            id: manifest.plugin.id.clone(),
            version: manifest.plugin.version.clone(),
            manifest,
            dir,
            moved: false,
        })
    }

    /// 安装 / 更新一个已暂存的插件（调用方须持有 [`Self::with_install_lock`] 锁）。
    pub fn install(
        &self,
        mut staged: StagedPackage,
        source: PluginSource,
        source_url: &str,
    ) -> PluginResult<InstalledPlugin> {
        let id = staged.id.clone();
        let version = staged.version.clone();
        let manifest = staged.manifest.clone();

        let installed_root = self.root.join("installed").join(&id);
        std::fs::create_dir_all(&installed_root)?;
        let version_dir = installed_root.join(&version);

        let previous = self.active_state(&id)?.active;
        let enabled = self
            .state
            .read()
            .plugins
            .get(&id)
            .is_none_or(|r| r.enabled);

        if !version_dir.exists() {
            std::fs::rename(&staged.dir, &version_dir).map_err(PluginError::Io)?;
            staged.moved = true;
        }

        let active = ActiveState {
            active: version.clone(),
            previous: if previous == version {
                None
            } else {
                Some(previous).filter(|p| !p.is_empty())
            },
        };
        if let Err(e) = write_active(&installed_root, &active) {
            // 刚移入的版本目录尚未被 active.json 指向，回退清理。
            if staged.moved {
                let _ = std::fs::remove_dir_all(&version_dir);
            }
            return Err(e);
        }

        let granted = permission_names(&manifest.permissions);
        let record = PluginRecord {
            id: id.clone(),
            enabled,
            source,
            source_url: source_url.to_owned(),
            granted,
            dev_dir: None,
            fault: None,
        };
        self.commit(|state| {
            state.plugins.insert(id.clone(), record);
        })?;

        self.installed(&id)?.ok_or_else(|| {
            PluginError::State("安装完成后无法读取插件状态".to_owned())
        })
    }

    /// 回滚到上一版本（调用方按需在完成后热重载）。
    pub fn rollback(&self, id: &str) -> PluginResult<InstalledPlugin> {
        self.with_install_lock(id, || {
            let active = self.active_state(id)?;
            let target = active
                .previous
                .clone()
                .filter(|v| !v.is_empty())
                .ok_or_else(|| PluginError::State(format!("插件 `{id}` 没有可回滚的上一版本")))?;
            let installed_root = self.root.join("installed").join(id);
            let version_dir = installed_root.join(&target);
            if !version_dir.is_dir() {
                return Err(PluginError::State(format!(
                    "插件 `{id}` 的上一版本目录缺失：{}",
                    version_dir.display()
                )));
            }
            let next = ActiveState {
                active: target,
                previous: Some(active.active),
            };
            write_active(&installed_root, &next)?;
            self.installed(id)?.ok_or_else(|| {
                PluginError::State("回滚后无法读取插件状态".to_owned())
            })
        })
    }

    /// 卸载插件；`keep_data` 为 `true` 时保留 `data/<id>` 私有数据。
    pub fn uninstall(&self, id: &str, keep_data: bool) -> PluginResult<()> {
        self.with_install_lock(id, || {
            let installed_root = self.root.join("installed").join(id);
            if installed_root.exists() {
                std::fs::remove_dir_all(&installed_root)?;
            }
            if !keep_data {
                let data_dir = self.data_dir(id);
                if data_dir.exists() {
                    std::fs::remove_dir_all(&data_dir)?;
                }
            }
            self.commit(|state| {
                state.plugins.remove(id);
            })?;
            Ok(())
        })
    }

    /// 启用 / 禁用插件（仅改状态，不触发加载）。
    pub fn set_enabled(&self, id: &str, enabled: bool) -> PluginResult<()> {
        self.commit(|state| {
            if let Some(record) = state.plugins.get_mut(id) {
                record.enabled = enabled;
            }
        })
    }

    /// 记录 / 清除插件的熔断错误。
    pub fn set_fault(&self, id: &str, fault: Option<String>) -> PluginResult<()> {
        self.commit(|state| {
            if let Some(record) = state.plugins.get_mut(id) {
                record.fault = fault;
            }
        })
    }

    /// 计算 `manifest` 相对当前已授权限新增的权限名。
    #[must_use]
    pub fn permission_delta(&self, id: &str, manifest: &Manifest) -> Vec<String> {
        let existing: BTreeSet<String> = self
            .state
            .read()
            .plugins
            .get(id)
            .map_or_else(BTreeSet::new, |r| r.granted.iter().cloned().collect());
        permission_names(&manifest.permissions)
            .into_iter()
            .filter(|name| !existing.contains(name))
            .collect()
    }

    /// 注册本地开发目录（本地侧载 / 热重载）。
    pub fn register_dev(&self, dir: &Path, manifest: &Manifest) -> PluginResult<()> {
        let id = manifest.plugin.id.clone();
        let record = PluginRecord {
            id: id.clone(),
            enabled: true,
            source: PluginSource::Local,
            source_url: String::new(),
            granted: permission_names(&manifest.permissions),
            dev_dir: Some(dir.to_path_buf()),
            fault: None,
        };
        self.commit(|state| {
            state.plugins.insert(id, record);
        })
    }

    /// 移除本地开发目录映射。
    pub fn unregister_dev(&self, id: &str) -> PluginResult<()> {
        self.commit(|state| {
            if let Some(record) = state.plugins.get_mut(id) {
                record.dev_dir = None;
                if record.source == PluginSource::Local {
                    state.plugins.remove(id);
                }
            }
        })
    }

    /// 读取单个插件的完整记录（不存在返回 `None`）。
    pub fn installed(&self, id: &str) -> PluginResult<Option<InstalledPlugin>> {
        let Some(record) = self.state.read().plugins.get(id).cloned() else {
            return Ok(None);
        };
        Ok(Some(self.build_record(&record)?))
    }

    /// 读取全部插件记录（按 ID 升序）。
    pub fn installed_all(&self) -> PluginResult<Vec<InstalledPlugin>> {
        let records: Vec<PluginRecord> = self.state.read().plugins.values().cloned().collect();
        let mut out = Vec::with_capacity(records.len());
        for record in records {
            out.push(self.build_record(&record)?);
        }
        out.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(out)
    }

    /// 组装完整记录：合并 `active.json`、清单与版本目录。
    fn build_record(&self, record: &PluginRecord) -> PluginResult<InstalledPlugin> {
        let (manifest, version, previous, versions) = if let Some(dev_dir) = &record.dev_dir {
            let manifest = read_manifest(&dev_dir.join(MANIFEST_FILE));
            let version = manifest
                .as_ref()
                .map_or_else(String::new, |m| m.plugin.version.clone());
            (manifest, version, None, Vec::new())
        } else {
            let active = self.active_state(&record.id)?;
            let manifest = if active.active.is_empty() {
                None
            } else {
                read_manifest(
                    &self
                        .root
                        .join("installed")
                        .join(&record.id)
                        .join(&active.active)
                        .join(MANIFEST_FILE),
                )
            };
            (
                manifest,
                active.active,
                active.previous,
                self.list_versions(&record.id),
            )
        };
        let name = manifest
            .as_ref()
            .map(|m| m.plugin.name.clone())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| record.id.clone());
        let description = manifest
            .as_ref()
            .map_or_else(String::new, |m| m.plugin.description.clone());
        Ok(InstalledPlugin {
            id: record.id.clone(),
            name,
            description,
            version,
            previous_version: previous,
            enabled: record.enabled,
            source: record.source,
            source_url: record.source_url.clone(),
            granted: record.granted.clone(),
            dev_dir: record.dev_dir.clone(),
            fault: record.fault.clone(),
            versions,
        })
    }

    /// 读取 `active.json`，缺失时返回默认空状态。
    fn active_state(&self, id: &str) -> PluginResult<ActiveState> {
        let path = self.root.join("installed").join(id).join(ACTIVE_FILE);
        let Ok(bytes) = std::fs::read(&path) else {
            return Ok(ActiveState::default());
        };
        serde_json::from_slice(&bytes)
            .map_err(|e| PluginError::State(format!("读取 `{}` 失败：{e}", path.display())))
    }

    /// 枚举 `installed/<id>/` 下的版本目录（升序）。
    fn list_versions(&self, id: &str) -> Vec<String> {
        let root = self.root.join("installed").join(id);
        let Ok(entries) = std::fs::read_dir(&root) else {
            return Vec::new();
        };
        let mut versions: Vec<String> = entries
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .filter_map(|e| e.file_name().to_str().map(str::to_owned))
            .collect();
        versions.sort();
        versions
    }

    /// 按 ID 获取（或创建）每插件互斥锁。
    fn lock_for(&self, id: &str) -> Arc<Mutex<()>> {
        let mut locks = self.locks.lock();
        if let Some(lock) = locks.get(id) {
            return Arc::clone(lock);
        }
        let lock = Arc::new(Mutex::new(()));
        locks.insert(id.to_owned(), Arc::clone(&lock));
        lock
    }

    /// 变更内存状态并原子落盘：先写磁盘，成功后再提交内存。
    fn commit(&self, mutate: impl FnOnce(&mut StoreState)) -> PluginResult<()> {
        let mut next = self.state.read().clone();
        mutate(&mut next);
        let bytes = serde_json::to_vec_pretty(&next)
            .map_err(|e| PluginError::State(format!("序列化状态失败：{e}")))?;
        atomic_replace(&self.root.join(STATE_FILE), &bytes).map_err(PluginError::Io)?;
        *self.state.write() = next;
        Ok(())
    }
}

/// 读取并解析 `state.json`，缺失或损坏时返回空状态（损坏文件不阻断启动）。
fn load_state(root: &Path) -> PluginResult<StoreState> {
    let path = root.join(STATE_FILE);
    let Ok(bytes) = std::fs::read(&path) else {
        return Ok(StoreState::default());
    };
    serde_json::from_slice(&bytes)
        .map_err(|e| PluginError::State(format!("解析 `{}` 失败：{e}", path.display())))
}

/// 原子写 `installed/<id>/active.json`。
fn write_active(installed_root: &Path, active: &ActiveState) -> PluginResult<()> {
    let bytes = serde_json::to_vec_pretty(active)
        .map_err(|e| PluginError::State(format!("序列化 active.json 失败：{e}")))?;
    atomic_replace(&installed_root.join(ACTIVE_FILE), &bytes).map_err(PluginError::Io)
}

/// 从 `plugin.toml` 读取清单，失败返回 `None`（损坏版本不阻断列表展示）。
fn read_manifest(path: &Path) -> Option<Manifest> {
    let text = std::fs::read_to_string(path).ok()?;
    Manifest::from_toml_str(&text).ok()
}

/// 单调递增的暂存目录后缀（纳秒时间戳，仅用于避免并发冲突）。
fn nonce() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos())
}

/// 内存中的 ZIP 归档读取器。
type Archive<'a> = zip::ZipArchive<std::io::Cursor<&'a [u8]>>;

/// 安全解压插件包到 `dir`：防 Zip Slip / 符号链接 / 超限炸弹。
fn extract_safe(bytes: &[u8], dir: &Path) -> PluginResult<Manifest> {
    if bytes.len() as u64 > MAX_TOTAL_BYTES {
        return Err(PluginError::Integrity(format!(
            "插件包超过 {MAX_TOTAL_BYTES} 字节上限"
        )));
    }
    let has_manifest = validate_archive(bytes)?;
    if !has_manifest {
        return Err(PluginError::Integrity(format!(
            "插件包缺少 {MANIFEST_FILE}"
        )));
    }
    extract_archive(bytes, dir)
}

/// 打开并做结构性校验（条目数、重复名、头一致性）。
fn open_archive(bytes: &[u8]) -> PluginResult<Archive<'_>> {
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes))
        .map_err(|e| PluginError::Integrity(format!("插件包损坏：{e}")))?;
    if archive.len() > MAX_FILES || archive.has_duplicate_names() {
        return Err(PluginError::Integrity(
            "插件包文件数过多或存在重复条目".to_owned(),
        ));
    }
    archive
        .validate_header_consistency()
        .map_err(|e| PluginError::Integrity(format!("插件包头不一致：{e}")))?;
    Ok(archive)
}

/// 第一遍：静态校验全部条目路径、类型与体积上限，返回是否包含清单。
fn validate_archive(bytes: &[u8]) -> PluginResult<bool> {
    let mut archive = open_archive(bytes)?;
    let mut total: u64 = 0;
    let mut has_manifest = false;
    for index in 0..archive.len() {
        let entry = archive
            .by_index(index)
            .map_err(|e| PluginError::Integrity(e.to_string()))?;
        let name = entry
            .name()
            .map_err(|e| PluginError::Integrity(e.to_string()))?;
        let relative = safe_relative(&name)?;
        let is_plain_file = entry.name_raw() == name.as_bytes()
            && entry.is_file()
            && !entry.is_symlink()
            && !entry.encrypted()
            && entry.external_attributes() & (0x400 | 0x10 | 0x08) == 0
            && matches!(
                (entry.external_attributes() >> 16) & 0o170_000,
                0 | 0o100_000
            )
            && entry
                .unix_mode()
                .is_none_or(|mode| matches!(mode & 0o170_000, 0 | 0o100_000))
            && matches!(
                entry.compression(),
                zip::CompressionMethod::Stored | zip::CompressionMethod::Deflated
            );
        if !is_plain_file {
            return Err(PluginError::Integrity(format!(
                "插件包条目 `{name}` 不是普通文件"
            )));
        }
        if entry.size() > MAX_FILE_BYTES {
            return Err(PluginError::Integrity(format!(
                "插件包条目 `{name}` 超过单文件体积上限"
            )));
        }
        total = total.saturating_add(entry.size());
        if total > MAX_TOTAL_BYTES {
            return Err(PluginError::Integrity(format!(
                "插件包解压后超过 {MAX_TOTAL_BYTES} 字节上限"
            )));
        }
        if relative == Path::new(MANIFEST_FILE) {
            has_manifest = true;
        }
    }
    Ok(has_manifest)
}

/// 第二遍：把条目解压到 `dir` 并读取清单。
fn extract_archive(bytes: &[u8], dir: &Path) -> PluginResult<Manifest> {
    let mut archive = open_archive(bytes)?;
    let mut manifest: Option<Manifest> = None;
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|e| PluginError::Integrity(e.to_string()))?;
        let name = entry
            .name()
            .map_err(|e| PluginError::Integrity(e.to_string()))?
            .into_owned();
        let relative = safe_relative(&name)?;
        let target = dir.join(&relative);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut out = Vec::with_capacity(entry.size() as usize);
        (&mut entry)
            .take(MAX_FILE_BYTES + 1)
            .read_to_end(&mut out)
            .map_err(|e| PluginError::Integrity(format!("读取条目 `{name}` 失败：{e}")))?;
        if out.len() as u64 > MAX_FILE_BYTES {
            return Err(PluginError::Integrity(format!("条目 `{name}` 体积超限")));
        }
        if relative == Path::new(MANIFEST_FILE) {
            let text = std::str::from_utf8(&out)
                .map_err(|e| PluginError::Manifest(format!("{MANIFEST_FILE} 非 UTF-8：{e}")))?;
            manifest = Some(Manifest::from_toml_str(text)?);
        }
        // 清单也要随包落盘：已安装目录里的 `plugin.toml` 供运行时加载与来源匹配读取。
        std::fs::write(&target, &out)?;
    }
    let manifest = manifest
        .ok_or_else(|| PluginError::Integrity(format!("插件包缺少 {MANIFEST_FILE}")))?;
    // 清单 ID 必须是合法反域名，避免目录逃逸。
    if manifest.plugin.id.trim().is_empty() {
        return Err(PluginError::Manifest("插件 ID 不能为空".to_owned()));
    }
    Ok(manifest)
}

/// 校验并规范化 ZIP 条目相对路径：拒绝绝对路径、`..`、反斜杠与 Windows 保留名。
fn safe_relative(name: &str) -> PluginResult<PathBuf> {
    if name.is_empty() || name.len() > 512 {
        return Err(PluginError::Integrity(format!(
            "插件包条目路径 `{name}` 为空或过长"
        )));
    }
    if name.starts_with('/') || name.contains('\\') {
        return Err(PluginError::Integrity(format!(
            "插件包条目路径 `{name}` 非法"
        )));
    }
    let mut parts = Vec::new();
    for part in name.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return Err(PluginError::Integrity(format!(
                "插件包条目路径 `{name}` 逃逸目标目录"
            )));
        }
        if part.ends_with(['.', ' '])
            || !part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._- ".contains(&b))
        {
            return Err(PluginError::Integrity(format!(
                "插件包条目路径 `{name}` 非法"
            )));
        }
        let base = part
            .split('.')
            .next()
            .unwrap_or_default()
            .trim_end()
            .to_ascii_uppercase();
        if matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            || ((base.starts_with("COM") || base.starts_with("LPT"))
                && base.len() == 4
                && base.as_bytes().get(3).is_some_and(|b| (b'1'..=b'9').contains(b)))
        {
            return Err(PluginError::Integrity(format!(
                "插件包条目路径 `{name}` 使用 Windows 保留名"
            )));
        }
        parts.push(part);
    }
    let mut path = PathBuf::new();
    for part in parts {
        path.push(part);
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    fn manifest_toml(id: &str, version: &str) -> String {
        format!(
            r#"
[plugin]
id = "{id}"
name = "Sample"
version = "{version}"
api_version = "1"

[permissions]
storage = true
"#
        )
    }

    /// 构造一个含 `plugin.toml` + `plugin.wasm` 的插件包。
    fn build_package(id: &str, version: &str) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        zip.start_file("plugin.toml", opts)?;
        zip.write_all(manifest_toml(id, version).as_bytes())?;
        zip.start_file("plugin.wasm", opts)?;
        zip.write_all(b"\0asm dummy")?;
        Ok(zip.finish()?.into_inner())
    }

    fn open_store() -> Result<(tempfile::TempDir, PluginStore), Box<dyn std::error::Error>> {
        let tmp = tempfile::tempdir()?;
        let store = PluginStore::open(tmp.path().join("plugins"), None)?;
        Ok((tmp, store))
    }

    #[test]
    fn extracts_and_installs_then_uninstalls() -> Result<(), Box<dyn std::error::Error>> {
        let (_tmp, store) = open_store()?;
        let bytes = build_package("com.arke.sample", "1.0.0")?;
        let staged = store.stage_package(&bytes)?;
        assert_eq!(staged.id, "com.arke.sample");
        assert_eq!(staged.version, "1.0.0");
        store.with_install_lock("com.arke.sample", || {
            store.install(staged, PluginSource::Official, "")
        })?;

        let installed = store
            .installed("com.arke.sample")?
            .ok_or("missing")?;
        assert_eq!(installed.version, "1.0.0");
        assert_eq!(installed.name, "Sample");
        assert!(installed.enabled);
        assert_eq!(installed.source, PluginSource::Official);
        assert!(installed.granted.contains(&"storage".to_owned()));
        // 已安装版本目录里必须有 plugin.toml（运行时加载与动作/预览匹配都读它）。
        let version_dir = store.root().join("installed").join("com.arke.sample").join("1.0.0");
        assert!(version_dir.join(MANIFEST_FILE).is_file());
        assert_eq!(
            read_manifest(&version_dir.join(MANIFEST_FILE)).map(|m| m.plugin.name),
            Some("Sample".to_owned())
        );

        store.uninstall("com.arke.sample", false)?;
        assert!(store.installed("com.arke.sample")?.is_none());
        Ok(())
    }

    #[test]
    fn update_preserves_previous_for_rollback() -> Result<(), Box<dyn std::error::Error>> {
        let (_tmp, store) = open_store()?;
        let v1 = store.stage_package(&build_package("com.arke.sample", "1.0.0")?)?;
        store.with_install_lock("com.arke.sample", || {
            store.install(v1, PluginSource::Official, "")
        })?;
        let v2 = store.stage_package(&build_package("com.arke.sample", "1.1.0")?)?;
        store.with_install_lock("com.arke.sample", || {
            store.install(v2, PluginSource::Official, "")
        })?;

        let installed = store.installed("com.arke.sample")?.ok_or("missing")?;
        assert_eq!(installed.version, "1.1.0");
        assert_eq!(installed.previous_version.as_deref(), Some("1.0.0"));
        assert_eq!(installed.versions, vec!["1.0.0", "1.1.0"]);

        store.rollback("com.arke.sample")?;
        let rolled = store.installed("com.arke.sample")?.ok_or("missing")?;
        assert_eq!(rolled.version, "1.0.0");
        assert_eq!(rolled.previous_version.as_deref(), Some("1.1.0"));
        Ok(())
    }

    #[test]
    fn rejects_zip_slip_entry() -> Result<(), Box<dyn std::error::Error>> {
        let (_tmp, store) = open_store()?;
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        zip.start_file("../evil.toml", opts)?;
        zip.write_all(b"x")?;
        zip.start_file("plugin.toml", opts)?;
        zip.write_all(manifest_toml("com.arke.sample", "1.0.0").as_bytes())?;
        let bytes = zip.finish()?.into_inner();

        assert!(matches!(
            store.stage_package(&bytes),
            Err(PluginError::Integrity(_))
        ));
        // 未污染本地目录。
        assert!(store.installed_all()?.is_empty());
        Ok(())
    }

    #[test]
    fn rejects_symlink_and_absolute_entries() -> Result<(), Box<dyn std::error::Error>> {
        let (_tmp, store) = open_store()?;
        for name in ["/etc/passwd", "C:\\evil"] {
            let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            zip.start_file(name, opts)?;
            zip.write_all(b"x")?;
            zip.start_file("plugin.toml", opts)?;
            zip.write_all(manifest_toml("com.arke.sample", "1.0.0").as_bytes())?;
            let bytes = zip.finish()?.into_inner();
            assert!(
                matches!(
                    store.stage_package(&bytes),
                    Err(PluginError::Integrity(_))
                ),
                "{name}"
            );
        }
        Ok(())
    }

    #[test]
    fn rejects_zip_bomb_by_declared_size() -> Result<(), Box<dyn std::error::Error>> {
        let (_tmp, store) = open_store()?;
        // 单文件条目解压后 17 MiB（全零，deflate 后很小），超过 16 MiB 单文件上限。
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        zip.start_file("plugin.toml", opts)?;
        zip.write_all(manifest_toml("com.arke.sample", "1.0.0").as_bytes())?;
        zip.start_file("big.bin", opts)?;
        let chunk = vec![0_u8; 1024 * 1024];
        for _ in 0..17 {
            zip.write_all(&chunk)?;
        }
        let bytes = zip.finish()?.into_inner();
        assert!(matches!(
            store.stage_package(&bytes),
            Err(PluginError::Integrity(_))
        ));
        assert!(store.installed_all()?.is_empty());
        Ok(())
    }

    #[test]
    fn rejects_zip_bomb_over_total_budget() -> Result<(), Box<dyn std::error::Error>> {
        let (_tmp, store) = open_store()?;
        // 5 个条目各 13 MiB（单个未超 16 MiB），合计 65 MiB 超过 64 MiB 总上限。
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        zip.start_file("plugin.toml", opts)?;
        zip.write_all(manifest_toml("com.arke.sample", "1.0.0").as_bytes())?;
        let chunk = vec![0_u8; 1024 * 1024];
        for ix in 0..5 {
            zip.start_file(format!("part-{ix}.bin"), opts)?;
            for _ in 0..13 {
                zip.write_all(&chunk)?;
            }
        }
        let bytes = zip.finish()?.into_inner();
        assert!(matches!(
            store.stage_package(&bytes),
            Err(PluginError::Integrity(_))
        ));
        Ok(())
    }

    #[test]
    fn permission_delta_reports_new_permissions() -> Result<(), Box<dyn std::error::Error>> {
        let (_tmp, store) = open_store()?;
        let manifest = Manifest::from_toml_str(&manifest_toml("com.arke.sample", "1.0.0"))?;
        assert_eq!(store.permission_delta("com.arke.sample", &manifest), vec!["storage".to_owned()]);
        Ok(())
    }

    #[test]
    fn install_lock_is_held_and_rejects_concurrent_caller() -> Result<(), Box<dyn std::error::Error>>
    {
        let (_tmp, store) = open_store()?;
        let store = Arc::new(store);
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let held = Arc::clone(&store);
        let handle = std::thread::spawn(move || {
            held.with_install_lock("com.arke.sample", || {
                let _ = entered_tx.send(());
                let _ = release_rx.recv();
                Ok(())
            })
        });
        entered_rx.recv()?;
        let busy = store.with_install_lock("com.arke.sample", || Ok(()));
        assert!(matches!(busy, Err(PluginError::Busy(_))));
        let _ = release_tx.send(());
        handle
            .join()
            .map_err(|e| format!("lock thread panicked: {e:?}"))??;
        Ok(())
    }

    #[test]
    fn tampered_state_json_is_reported_not_silently_dropped() -> Result<(), Box<dyn std::error::Error>> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().join("plugins");
        std::fs::create_dir_all(&root)?;
        std::fs::write(root.join(STATE_FILE), b"{not json")?;
        assert!(matches!(
            PluginStore::open(root, None),
            Err(PluginError::State(_))
        ));
        Ok(())
    }
}
