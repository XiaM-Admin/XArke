//! 插件运行时：`wasmtime` 引擎封装、调用级 Store 调度、熔断器与超时控制。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use wasmtime::component::{Component, HasSelf, Linker, ResourceTable};
use wasmtime::{Config, Engine, Store, Strategy, Trap, UpdateDeadline};
use wasmtime_wasi::{WasiCtx, WasiCtxView, WasiView};

use crate::bindings;
use crate::bindings::arke::plugin::host::Host;
use crate::error::{PluginError, PluginResult};
use crate::manifest::Manifest;
use crate::sandbox::{self, PluginLimiter, ScopedCap};

/// 单次调用最多记录的宿主桥调用条数，防止恶意插件高频调用耗尽宿主内存。
const MAX_RECORDS: usize = 256;
/// 单条 log/notify 字符串的最大长度（4 KiB）。
const MAX_LOG_BYTES: usize = 4 * 1024;
/// 单次 `storage_set` 键值写入上限（1 MiB）。
const MAX_STORAGE_VALUE_BYTES: usize = 1024 * 1024;

/// 插件宿主运行时配置。
#[derive(Debug, Clone)]
pub struct RuntimeConfig {
    /// epoch 递增间隔，决定超时的最小粒度。
    pub epoch_interval: Duration,
    /// 未显式指定时的单次调用超时。
    pub default_timeout: Duration,
    /// 普通权限下的线性内存上限（字节）。
    pub default_memory_limit: usize,
    /// `high_memory` 权限下的线性内存上限（字节）。
    pub high_memory_limit: usize,
    /// 连续失败多少次后打开熔断器。
    pub circuit_threshold: u32,
    /// 熔断器打开多久后允许一次半开探测。
    pub circuit_retry_after: Duration,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            epoch_interval: Duration::from_millis(10),
            default_timeout: Duration::from_secs(2),
            default_memory_limit: sandbox::DEFAULT_MEMORY_LIMIT,
            high_memory_limit: sandbox::HIGH_MEMORY_LIMIT,
            circuit_threshold: 5,
            circuit_retry_after: Duration::from_secs(30),
        }
    }
}

/// 插件宿主引擎：持有 [`Engine`]、后台 epoch 心跳与组件编译缓存。
///
/// 所有 [`LoadedPlugin`] 共享同一个引擎实例，以实现编译产物与代码内存的去重。
pub struct PluginEngine {
    engine: Engine,
    config: RuntimeConfig,
    ticker: Option<EpochTicker>,
    compile_cache: Mutex<HashMap<String, Arc<Component>>>,
}

impl std::fmt::Debug for PluginEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginEngine")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl PluginEngine {
    /// 按给定配置创建引擎并启动 epoch 心跳线程。
    pub fn new(config: &RuntimeConfig) -> PluginResult<Self> {
        let mut wasm_config = Config::new();
        wasm_config.strategy(Strategy::Cranelift);
        wasm_config.epoch_interruption(true);
        wasm_config.parallel_compilation(true);

        let engine = Engine::new(&wasm_config)
            .map_err(|e| PluginError::Engine(format!("创建 wasmtime 引擎失败：{e}")))?;
        let ticker = EpochTicker::spawn(engine.clone(), config.epoch_interval)?;
        Ok(Self {
            engine,
            config: config.clone(),
            ticker: Some(ticker),
            compile_cache: Mutex::new(HashMap::new()),
        })
    }

    /// 返回底层 [`Engine`] 的引用。
    #[must_use]
    pub const fn engine(&self) -> &Engine {
        &self.engine
    }

    /// 返回引擎运行时配置的引用。
    #[must_use]
    pub const fn config(&self) -> &RuntimeConfig {
        &self.config
    }

    /// 编译（或从缓存命中）一个 Component Model 组件。
    ///
    /// 缓存以组件字节的 SHA-256 摘要为键，重复加载同一字节不会重复编译。
    pub fn compile(&self, bytes: &[u8]) -> PluginResult<Arc<Component>> {
        let key = sha256_hex(bytes);
        if let Some(component) = self.compile_cache.lock().get(&key) {
            return Ok(Arc::clone(component));
        }
        let component = Component::new(&self.engine, bytes)
            .map_err(|e| PluginError::InvalidComponent(format!("{e:?}")))?;
        let component = Arc::new(component);
        self.compile_cache
            .lock()
            .insert(key, Arc::clone(&component));
        Ok(component)
    }
}

impl Drop for PluginEngine {
    fn drop(&mut self) {
        if let Some(ticker) = self.ticker.take() {
            ticker.stop();
        }
    }
}

/// 后台线程：以固定间隔递增引擎 epoch，使 CPU 密集插件可被中断。
struct EpochTicker {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl EpochTicker {
    /// 启动 epoch 心跳线程。
    fn spawn(engine: Engine, interval: Duration) -> PluginResult<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_handle = Arc::clone(&stop);
        let handle = thread::Builder::new()
            .name("arke-plugin-epoch".to_owned())
            .spawn(move || {
                while !stop_handle.load(Ordering::Relaxed) {
                    engine.increment_epoch();
                    thread::sleep(interval);
                }
            })
            .map_err(|e| PluginError::Engine(format!("启动 epoch 心跳线程失败：{e}")))?;
        Ok(Self {
            stop,
            handle: Some(handle),
        })
    }

    /// 请求线程退出并等待其结束。
    fn stop(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// 插件熔断器状态（线程安全，供多个调用方共享）。
#[derive(Debug)]
pub struct CircuitBreaker {
    state: Mutex<CircuitState>,
    threshold: u32,
    retry_after: Duration,
}

/// 熔断器内部状态。
#[derive(Debug)]
struct CircuitState {
    open: bool,
    open_until: Option<Instant>,
    consecutive_failures: u32,
}

impl CircuitBreaker {
    /// 构造熔断器。
    #[must_use]
    pub fn new(threshold: u32, retry_after: Duration) -> Self {
        Self {
            state: Mutex::new(CircuitState {
                open: false,
                open_until: None,
                consecutive_failures: 0,
            }),
            threshold: threshold.max(1),
            retry_after,
        }
    }

    /// 熔断器是否允许本次调用（关闭态或半开探测允许，打开态拒绝）。
    pub fn allow(&self) -> PluginResult<()> {
        let state = self.state.lock();
        if state.open
            && let Some(until) = state.open_until
            && Instant::now() < until
        {
            return Err(PluginError::CircuitOpen(format!(
                "插件熔断中，{:.0}s 后可重试",
                until.duration_since(Instant::now()).as_secs_f32().max(0.0)
            )));
        }
        drop(state);
        Ok(())
    }

    /// 记录一次成功，关闭熔断器并清零连续失败计数。
    pub fn record_success(&self) {
        let mut state = self.state.lock();
        state.open = false;
        state.open_until = None;
        state.consecutive_failures = 0;
    }

    /// 记录一次失败，达到阈值则打开熔断器。
    pub fn record_failure(&self) {
        let mut state = self.state.lock();
        state.consecutive_failures = state.consecutive_failures.saturating_add(1);
        if state.consecutive_failures >= self.threshold {
            state.open = true;
            state.open_until = Some(Instant::now() + self.retry_after);
        }
    }
}

/// 已加载的单个插件：清单、编译后的组件、私有数据目录与熔断器。
pub struct LoadedPlugin {
    manifest: Manifest,
    component: Arc<Component>,
    data_dir: PathBuf,
    wasm_path: PathBuf,
    breaker: CircuitBreaker,
    engine: Arc<PluginEngine>,
}

impl std::fmt::Debug for LoadedPlugin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoadedPlugin")
            .field("id", &self.manifest.plugin.id)
            .field("data_dir", &self.data_dir)
            .field("wasm_path", &self.wasm_path)
            .finish_non_exhaustive()
    }
}

impl LoadedPlugin {
    /// 由已验证的清单、编译组件与私有目录构造插件句柄。
    #[must_use]
    pub fn new(
        manifest: Manifest,
        component: Arc<Component>,
        data_dir: PathBuf,
        wasm_path: PathBuf,
        engine: Arc<PluginEngine>,
        threshold: u32,
        retry_after: Duration,
    ) -> Self {
        Self {
            manifest,
            component,
            data_dir,
            wasm_path,
            breaker: CircuitBreaker::new(threshold, retry_after),
            engine,
        }
    }

    /// 返回插件清单的引用。
    #[must_use]
    pub const fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// 返回插件私有数据目录。
    #[must_use]
    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// 返回插件 `plugin.wasm` 的本地路径（用于热重载监听）。
    #[must_use]
    pub fn wasm_path(&self) -> &Path {
        &self.wasm_path
    }

    /// 以给定能力范围调用插件 `init` 导出。
    ///
    /// 每次调用都新建独立 `Store`，因此不同调用之间不共享任何 guest 状态；
    /// 超时、内存限额与熔断都在本方法内生效。
    pub fn init(&self, cap: &ScopedCap, timeout: Duration) -> PluginResult<InitOutcome> {
        self.init_inner(cap, timeout, None)
    }

    /// 以给定能力范围调用插件 `init`，并支持外部取消令牌。
    ///
    /// `cancel` 被置位后，宿主会在下一个 epoch tick 中断执行并返回
    /// [`PluginError::Cancelled`]，用于在毫秒级停止死循环插件。
    pub fn init_cancellable(
        &self,
        cap: &ScopedCap,
        timeout: Duration,
        cancel: &Arc<AtomicBool>,
    ) -> PluginResult<InitOutcome> {
        self.init_inner(cap, timeout, Some(Arc::clone(cancel)))
    }

    /// `init` 的共享实现，`cancel` 为 `None` 时仅按时长超时中断。
    fn init_inner(
        &self,
        cap: &ScopedCap,
        timeout: Duration,
        cancel: Option<Arc<AtomicBool>>,
    ) -> PluginResult<InitOutcome> {
        self.breaker.allow()?;

        let memory_denied = Arc::new(AtomicBool::new(false));
        let cancelled = Arc::new(AtomicBool::new(false));
        let timed_out = Arc::new(AtomicBool::new(false));
        let context = Arc::new(CallContext {
            plugin_id: self.manifest.plugin.id.clone(),
            data_dir: self.data_dir.clone(),
            cap: cap.clone(),
            records: Mutex::new(Vec::new()),
        });

        let memory_limit = self.memory_limit();
        let mut store = Store::new(
            self.engine.engine(),
            CallState {
                wasi: sandbox::build_wasi_ctx(&self.data_dir, cap.storage)?,
                table: ResourceTable::new(),
                limiter: PluginLimiter::new(memory_limit, Arc::clone(&memory_denied)),
                context: Arc::clone(&context),
            },
        );
        store.limiter(|state| &mut state.limiter);

        // 以「每个 epoch tick 检查一次」的方式同时实现超时与外部取消。
        store.set_epoch_deadline(1);
        let cancel_cb = cancel;
        let cancelled_cb = Arc::clone(&cancelled);
        let timed_out_cb = Arc::clone(&timed_out);
        let deadline = Instant::now() + timeout;
        store.epoch_deadline_callback(move |_hook| {
            if let Some(c) = &cancel_cb
                && c.load(Ordering::SeqCst)
            {
                cancelled_cb.store(true, Ordering::SeqCst);
                return Err(wasmtime::Error::new(std::io::Error::other(
                    "插件调用已被取消",
                )));
            }
            if Instant::now() >= deadline {
                timed_out_cb.store(true, Ordering::SeqCst);
                return Err(wasmtime::Error::new(std::io::Error::other(
                    "插件执行超过调用时限",
                )));
            }
            Ok(UpdateDeadline::Continue(1))
        });

        let mut linker = Linker::<CallState>::new(self.engine.engine());
        wasmtime_wasi::p2::add_to_linker_sync(&mut linker)
            .map_err(|e| PluginError::Engine(e.to_string()))?;
        bindings::arke::plugin::host::add_to_linker::<CallState, HasSelf<CallState>>(
            &mut linker,
            |state| state,
        )
        .map_err(|e| PluginError::Engine(e.to_string()))?;

        let plugin = bindings::Plugin::instantiate(&mut store, &self.component, &linker)
            .map_err(|e| PluginError::InvalidComponent(format!("{e:?}")))?;

        match plugin.call_init(&mut store) {
            Ok(Ok(result)) => {
                self.breaker.record_success();
                Ok(InitOutcome {
                    name: result.name,
                    version: result.version,
                    records: std::mem::take(&mut context.records.lock()),
                })
            }
            Ok(Err(message)) => {
                self.breaker.record_failure();
                Err(PluginError::Guest(message))
            }
            Err(e) => {
                self.breaker.record_failure();
                Err(map_trap(
                    e,
                    memory_denied.load(Ordering::SeqCst),
                    cancelled.load(Ordering::SeqCst),
                    timed_out.load(Ordering::SeqCst),
                ))
            }
        }
    }

    /// 依据清单权限计算本次调用的线性内存上限。
    fn memory_limit(&self) -> usize {
        if self.manifest.permissions.high_memory {
            self.engine.config().high_memory_limit
        } else {
            self.engine.config().default_memory_limit
        }
    }
}

/// 插件 `init` 成功返回的结构化结果与观测记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitOutcome {
    /// 插件展示名（由组件返回）。
    pub name: String,
    /// 插件版本（由组件返回）。
    pub version: String,
    /// 本次调用期间捕获的宿主桥调用记录。
    pub records: Vec<CallRecord>,
}

/// 一次调用期间插件通过宿主桥产生的观测记录（供运维中心与测试断言）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallRecord {
    /// 调用宿主日志。
    Log {
        /// 日志级别（`LogLevel` 的调试表示）。
        level: String,
        /// 日志正文。
        message: String,
    },
    /// 调用系统通知。
    Notify {
        /// 通知标题。
        title: String,
        /// 通知正文。
        body: String,
    },
    /// 写入私有存储。
    StorageSet {
        /// 存储键。
        key: String,
        /// 存储值。
        value: String,
    },
    /// 读取私有存储。
    StorageGet {
        /// 存储键。
        key: String,
    },
    /// 删除私有存储键。
    StorageDelete {
        /// 存储键。
        key: String,
    },
}

/// 单次插件调用的不可变上下文，`CallState` 经 `Arc` 共享它。
struct CallContext {
    plugin_id: String,
    data_dir: PathBuf,
    cap: ScopedCap,
    records: Mutex<Vec<CallRecord>>,
}

/// 每次插件调用新建的 `Store` 数据：同时满足 `WasiView` 与 `arke:plugin/host::Host`。
struct CallState {
    wasi: WasiCtx,
    table: ResourceTable,
    limiter: PluginLimiter,
    context: Arc<CallContext>,
}

impl WasiView for CallState {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.table,
        }
    }
}

impl Host for CallState {
    fn log(&mut self, level: bindings::arke::plugin::types::LogLevel, message: String) {
        let level = format!("{level:?}");
        log::debug!(target: "arke.plugins", "[{}] {level}: {message}", self.context.plugin_id);
        let message = truncate_utf8(message, MAX_LOG_BYTES);
        let mut records = self.context.records.lock();
        if records.len() < MAX_RECORDS {
            records.push(CallRecord::Log { level, message });
        }
    }

    fn notify(&mut self, title: String, body: String) {
        if !self.context.cap.notify {
            // `notify` 在 WIT 契约中无错误通道，未授权时静默丢弃。
            return;
        }
        let title = truncate_utf8(title, MAX_LOG_BYTES);
        let body = truncate_utf8(body, MAX_LOG_BYTES);
        let mut records = self.context.records.lock();
        if records.len() < MAX_RECORDS {
            records.push(CallRecord::Notify { title, body });
        }
    }

    fn progress(&mut self, task_id: String, percent: u32, label: String) {
        log::debug!(target: "arke.plugins", "progress {task_id} {percent}% {label}");
    }

    fn set_clipboard(&mut self, text: String) -> Result<(), String> {
        if !self.context.cap.clipboard {
            return Err("权限拒绝：未授权 clipboard".to_owned());
        }
        // 剪贴板由宿主 UI 线程实现，核心运行时仅校验权限。
        let _ = text;
        Ok(())
    }

    fn storage_get(&mut self, key: String) -> Result<Option<String>, String> {
        let result = self.host_storage_get(&key);
        let mut records = self.context.records.lock();
        if records.len() < MAX_RECORDS {
            records.push(CallRecord::StorageGet { key });
        }
        result
    }

    fn storage_set(&mut self, key: String, value: String) -> Result<(), String> {
        let result = self.host_storage_set(&key, &value);
        let mut records = self.context.records.lock();
        if records.len() < MAX_RECORDS {
            records.push(CallRecord::StorageSet {
                key,
                value: truncate_utf8(value, MAX_STORAGE_VALUE_BYTES),
            });
        }
        result
    }

    fn storage_delete(&mut self, key: String) -> Result<(), String> {
        let result = self.host_storage_delete(&key);
        let mut records = self.context.records.lock();
        if records.len() < MAX_RECORDS {
            records.push(CallRecord::StorageDelete { key });
        }
        result
    }

    fn read_file(&mut self, path: String) -> Result<Vec<u8>, String> {
        self.host_read_file(&path)
    }

    fn write_file(&mut self, path: String, data: Vec<u8>) -> Result<(), String> {
        self.host_write_file(&path, &data)
    }

    fn http_fetch(&mut self, url: String) -> Result<Vec<u8>, String> {
        self.host_http_fetch(&url)
    }
}

impl CallState {
    /// 由存储键解析出已通过词法与穿越校验的绝对路径。
    fn storage_path(&self, key: &str) -> Result<PathBuf, String> {
        let rel = sandbox::sanitize_storage_key(key).map_err(|e| e.to_string())?;
        sandbox::resolve_within(&self.context.data_dir, &rel).map_err(|e| e.to_string())
    }

    /// 读取插件私有存储中的一个键。
    fn host_storage_get(&self, key: &str) -> Result<Option<String>, String> {
        if !self.context.cap.storage {
            return Err("权限拒绝：未授权 storage".to_owned());
        }
        let path = self.storage_path(key)?;
        match std::fs::read_to_string(&path) {
            Ok(value) => Ok(Some(value)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("读取存储键 `{key}` 失败：{e}")),
        }
    }

    /// 写入插件私有存储中的一个键。
    fn host_storage_set(&self, key: &str, value: &str) -> Result<(), String> {
        if !self.context.cap.storage {
            return Err("权限拒绝：未授权 storage".to_owned());
        }
        if value.len() > MAX_STORAGE_VALUE_BYTES {
            return Err(format!(
                "存储值超过上限 {MAX_STORAGE_VALUE_BYTES} 字节"
            ));
        }
        let path = self.storage_path(key)?;
        std::fs::write(&path, value).map_err(|e| format!("写入存储键 `{key}` 失败：{e}"))
    }

    /// 删除插件私有存储中的一个键。
    fn host_storage_delete(&self, key: &str) -> Result<(), String> {
        if !self.context.cap.storage {
            return Err("权限拒绝：未授权 storage".to_owned());
        }
        let path = self.storage_path(key)?;
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("删除存储键 `{key}` 失败：{e}")),
        }
    }

    /// 读取宿主要求授权的文件内容。
    fn host_read_file(&self, path: &str) -> Result<Vec<u8>, String> {
        let resolved = sandbox::canonicalize_existing(Path::new(path))
            .map_err(|e| format!("路径 `{path}` 无效：{e}"))?;
        if !self.context.cap.allows_read(&resolved) {
            return Err(format!("权限拒绝：不允许读取 `{path}`"));
        }
        std::fs::read(&resolved).map_err(|e| format!("读取 `{path}` 失败：{e}"))
    }

    /// 写入宿主要求授权的文件内容。
    fn host_write_file(&self, path: &str, data: &[u8]) -> Result<(), String> {
        let resolved = sandbox::canonicalize_existing(Path::new(path))
            .map_err(|e| format!("路径 `{path}` 无效：{e}"))?;
        if !self.context.cap.allows_write(&resolved) {
            return Err(format!("权限拒绝：不允许写入 `{path}`"));
        }
        std::fs::write(&resolved, data).map_err(|e| format!("写入 `{path}` 失败：{e}"))
    }

    /// 通过域名白名单代理 HTTPS 请求。
    fn host_http_fetch(&self, url: &str) -> Result<Vec<u8>, String> {
        let host = sandbox::extract_https_host(url).map_err(|e| e.to_string())?;
        if !self.context.cap.allows_host(host) {
            return Err(format!("权限拒绝：域名 `{host}` 不在白名单内"));
        }
        // 网络后端由后续子任务接入；这里对已授权域名给出明确的未实现错误。
        Err(format!("http-fetch 尚未接入网络后端（{url}）"))
    }
}

/// 把 `wasmtime` 执行错误映射为语义化的 [`PluginError`]。
fn map_trap(
    error: wasmtime::Error,
    memory_denied: bool,
    cancelled: bool,
    timed_out: bool,
) -> PluginError {
    if cancelled {
        return PluginError::Cancelled("插件调用已被取消".to_owned());
    }
    if timed_out {
        return PluginError::Timeout("插件执行超过调用时限".to_owned());
    }
    if memory_denied {
        return PluginError::ResourceLimit("插件线性内存超过上限".to_owned());
    }
    if let Some(trap) = error.downcast_ref::<Trap>() {
        if *trap == Trap::Interrupt {
            return PluginError::Timeout("插件执行超过调用时限".to_owned());
        }
        return PluginError::Trap(format!("{trap}"));
    }
    PluginError::Engine(error.to_string())
}

/// 将字符串截断到 `max_bytes` 字节，且始终落在合法 UTF-8 字符边界上。
fn truncate_utf8(s: String, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_owned()
}

/// 计算字节序列的 SHA-256 十六进制摘要。
fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    use std::fmt::Write as _;
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_utf8_respects_char_boundaries() {
        // "中" 占 3 字节，截断到 4 字节时应保留完整 "中" 而不是半个字符。
        assert_eq!(truncate_utf8("中文".to_owned(), 4), "中");
        assert_eq!(truncate_utf8("abc".to_owned(), 4), "abc");
    }

    /// 构造带私有数据目录与指定 storage 能力的最小调用状态。
    fn test_state(storage: bool) -> PluginResult<(CallState, tempfile::TempDir)> {
        let dir = tempfile::tempdir()?;
        let context = Arc::new(CallContext {
            plugin_id: "com.arke.test".to_owned(),
            data_dir: dir.path().to_path_buf(),
            cap: ScopedCap {
                storage,
                ..ScopedCap::default()
            },
            records: Mutex::new(Vec::new()),
        });
        let state = CallState {
            wasi: sandbox::build_wasi_ctx(dir.path(), storage)?,
            table: ResourceTable::new(),
            limiter: PluginLimiter::new(64 * 1024, Arc::new(AtomicBool::new(false))),
            context,
        };
        Ok((state, dir))
    }

    #[test]
    fn log_caps_records_and_truncates_message() -> PluginResult<()> {
        let (mut state, _dir) = test_state(false)?;
        let context = Arc::clone(&state.context);
        for _ in 0..300 {
            Host::log(
                &mut state,
                crate::bindings::arke::plugin::types::LogLevel::Info,
                "x".repeat(6_000),
            );
        }
        let records = context.records.lock();
        assert_eq!(records.len(), MAX_RECORDS);
        let CallRecord::Log { message, .. } = &records[0] else {
            return Err(PluginError::Engine("预期 Log 记录".to_owned()));
        };
        assert_eq!(message.len(), MAX_LOG_BYTES);
        drop(records);
        Ok(())
    }

    #[test]
    fn storage_set_writes_within_limit() -> PluginResult<()> {
        let (mut state, dir) = test_state(true)?;
        Host::storage_set(&mut state, "state.json".to_owned(), "v".to_owned())
            .map_err(PluginError::Guest)?;
        assert_eq!(std::fs::read_to_string(dir.path().join("state.json"))?, "v");
        Ok(())
    }

    #[test]
    fn storage_set_rejects_oversized_value() -> PluginResult<()> {
        let (mut state, dir) = test_state(true)?;
        let result = Host::storage_set(
            &mut state,
            "state.json".to_owned(),
            "x".repeat(MAX_STORAGE_VALUE_BYTES + 1),
        );
        assert!(result.is_err());
        assert!(!dir.path().join("state.json").exists());
        Ok(())
    }

    #[test]
    fn storage_set_rejects_key_escape() -> PluginResult<()> {
        let (mut state, _dir) = test_state(true)?;
        let result = Host::storage_set(&mut state, "../escape".to_owned(), "v".to_owned());
        assert!(result.is_err());
        Ok(())
    }

    #[test]
    fn storage_set_denied_without_permission() -> PluginResult<()> {
        let (mut state, _dir) = test_state(false)?;
        let result = Host::storage_set(&mut state, "state.json".to_owned(), "v".to_owned());
        assert_eq!(result, Err("权限拒绝：未授权 storage".to_owned()));
        Ok(())
    }

    #[test]
    fn circuit_breaker_opens_after_threshold() {
        let breaker = CircuitBreaker::new(2, Duration::from_secs(60));
        assert!(breaker.allow().is_ok());
        breaker.record_failure();
        assert!(breaker.allow().is_ok());
        breaker.record_failure();
        assert!(matches!(
            breaker.allow(),
            Err(PluginError::CircuitOpen(_))
        ));
    }

    #[test]
    fn circuit_breaker_recovers_after_retry_window() {
        let breaker = CircuitBreaker::new(1, Duration::ZERO);
        breaker.record_failure();
        // retry_after 为 0，半开探测立即被允许。
        assert!(breaker.allow().is_ok());
        breaker.record_success();
        assert!(breaker.allow().is_ok());
    }

    #[test]
    fn sha256_hex_is_stable() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
