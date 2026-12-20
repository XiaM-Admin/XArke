//! 插件运行时：`wasmtime` 引擎封装、调用级 Store 调度、熔断器与超时控制。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use wasmtime::component::{Component, HasSelf, Linker, ResourceTable, Val};
use wasmtime::{Config, Engine, Store, Strategy, Trap, UpdateDeadline};
use wasmtime_wasi::{WasiCtx, WasiCtxView, WasiView};

use crate::bindings;
use crate::bindings::arke::plugin::host::Host;
use crate::error::{PluginError, PluginResult};
use crate::manifest::Manifest;
use crate::sandbox::{self, PluginLimiter, ScopedCap};
use crate::util::atomic_replace;

/// `actions` 接口的组件导出名。
pub const ACTIONS_INTERFACE: &str = "arke:plugin/actions@1.0.0";
/// `preview` 接口的组件导出名。
pub const PREVIEW_INTERFACE: &str = "arke:plugin/preview@1.0.0";
/// `columns` 接口的组件导出名。
pub const COLUMNS_INTERFACE: &str = "arke:plugin/columns@1.0.0";
/// `search` 接口的组件导出名。
pub const SEARCH_INTERFACE: &str = "arke:plugin/search@1.0.0";
/// `ui` 接口的组件导出名。
pub const UI_INTERFACE: &str = "arke:plugin/ui@1.0.0";
/// `hooks` 接口的组件导出名。
pub const HOOKS_INTERFACE: &str = "arke:plugin/hooks@1.0.0";

/// 搜索提供者查询的默认超时（500 ms）。
pub const SEARCH_QUERY_TIMEOUT: Duration = Duration::from_millis(500);
/// 文本抽取的默认超时（1 秒）。
pub const EXTRACT_TEXT_TIMEOUT: Duration = Duration::from_secs(1);
/// 侧边面板单次调用（`render-panel` / `handle-event`）的默认超时（2 秒）。
pub const UI_CALL_TIMEOUT: Duration = Duration::from_secs(2);
/// 生命周期钩子单次调用的超时（1 秒）。
pub const HOOK_CALL_TIMEOUT: Duration = Duration::from_secs(1);
/// 文本抽取允许的最大输出字节数（4 MiB）。
pub const MAX_EXTRACT_TEXT_BYTES: usize = 4 * 1024 * 1024;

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
        let (mut store, context, flags) = self.prepare_call(cap, timeout, cancel)?;
        let linker = self.new_linker()?;
        let plugin = match bindings::Plugin::instantiate(&mut store, &self.component, &linker) {
            Ok(plugin) => plugin,
            // 实例化期间 epoch 回调就可能命中（已置位取消/超时）：按语义化错误返回，而不是 InvalidComponent。
            Err(e) if flags.triggered() => {
                self.breaker.record_failure();
                return Err(flags.map_trap(e));
            }
            Err(e) => return Err(PluginError::InvalidComponent(format!("{e:?}"))),
        };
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
                Err(flags.map_trap(e))
            }
        }
    }

    /// 构造一次调用的 `Store`、上下文与超时/取消/内存标志（init 与扩展点调用共用）。
    fn prepare_call(
        &self,
        cap: &ScopedCap,
        timeout: Duration,
        cancel: Option<Arc<AtomicBool>>,
    ) -> PluginResult<(Store<CallState>, Arc<CallContext>, CallFlags)> {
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
        let flags = CallFlags {
            memory_denied,
            cancelled,
            timed_out,
        };
        Ok((store, context, flags))
    }

    /// 构造带 WASI 与 `arke:plugin/host` 的调用级 `Linker`。
    fn new_linker(&self) -> PluginResult<Linker<CallState>> {
        let mut linker = Linker::<CallState>::new(self.engine.engine());
        wasmtime_wasi::p2::add_to_linker_sync(&mut linker)
            .map_err(|e| PluginError::Engine(e.to_string()))?;
        bindings::arke::plugin::host::add_to_linker::<CallState, HasSelf<CallState>>(
            &mut linker,
            |state| state,
        )
        .map_err(|e| PluginError::Engine(e.to_string()))?;
        Ok(linker)
    }

    /// 调用 `arke:plugin/actions@1.0.0` 的 `run-action` 导出。
    ///
    /// 返回插件给出的结构化结果文本；`form_values` 需先经
    /// [`crate::ext::validate_form`] 校验。`cancel` 置位后在下一个 epoch tick 中断。
    pub fn run_action(
        &self,
        action_id: &str,
        files: &[FileRef],
        form_values: &[(String, String)],
        cap: &ScopedCap,
        timeout: Duration,
        cancel: Option<&Arc<AtomicBool>>,
    ) -> PluginResult<String> {
        let params = vec![
            Val::String(action_id.to_owned()),
            Val::List(files.iter().map(FileRef::to_val).collect()),
            Val::List(
                form_values
                    .iter()
                    .map(|(key, value)| {
                        Val::Tuple(vec![Val::String(key.clone()), Val::String(value.clone())])
                    })
                    .collect(),
            ),
        ];
        let value = self.invoke_export(
            ACTIONS_INTERFACE,
            "run-action",
            params,
            cap,
            timeout,
            cancel.cloned(),
        )?;
        decode_string_result(value, "run-action")
    }

    /// 调用 `arke:plugin/preview@1.0.0` 的 `render-preview` 导出。
    pub fn render_preview(
        &self,
        file: &FileRef,
        width: u32,
        height: u32,
        cap: &ScopedCap,
        timeout: Duration,
        cancel: Option<&Arc<AtomicBool>>,
    ) -> PluginResult<PreviewRender> {
        let params = vec![file.to_val(), Val::U32(width), Val::U32(height)];
        let value = self.invoke_export(
            PREVIEW_INTERFACE,
            "render-preview",
            params,
            cap,
            timeout,
            cancel.cloned(),
        )?;
        decode_preview_result(value)
    }

    /// 调用 `arke:plugin/columns@1.0.0` 的 `evaluate-cells` 导出。
    ///
    /// 返回按 `(文件, 列/徽章 ID)` 展开的单元格矩阵；`col_ids` 可混用列 ID 与徽章 ID。
    pub fn evaluate_cells(
        &self,
        files: &[FileRef],
        col_ids: &[String],
        cap: &ScopedCap,
        timeout: Duration,
        cancel: Option<&Arc<AtomicBool>>,
    ) -> PluginResult<Vec<Vec<CellValue>>> {
        let params = vec![
            Val::List(files.iter().map(FileRef::to_val).collect()),
            Val::List(col_ids.iter().cloned().map(Val::String).collect()),
        ];
        let value = self.invoke_export(
            COLUMNS_INTERFACE,
            "evaluate-cells",
            params,
            cap,
            timeout,
            cancel.cloned(),
        )?;
        decode_cells_result(value)
    }

    /// 调用 `arke:plugin/columns@1.0.0` 的 `evaluate-columns` 导出（纯文本列）。
    pub fn evaluate_columns(
        &self,
        files: &[FileRef],
        col_ids: &[String],
        cap: &ScopedCap,
        timeout: Duration,
        cancel: Option<&Arc<AtomicBool>>,
    ) -> PluginResult<Vec<Vec<String>>> {
        let params = vec![
            Val::List(files.iter().map(FileRef::to_val).collect()),
            Val::List(col_ids.iter().cloned().map(Val::String).collect()),
        ];
        let value = self.invoke_export(
            COLUMNS_INTERFACE,
            "evaluate-columns",
            params,
            cap,
            timeout,
            cancel.cloned(),
        )?;
        decode_columns_result(value)
    }

    /// 调用 `arke:plugin/columns@1.0.0` 的 `get-properties` 导出，返回键值对列表。
    pub fn get_properties(
        &self,
        file: &FileRef,
        cap: &ScopedCap,
        timeout: Duration,
        cancel: Option<&Arc<AtomicBool>>,
    ) -> PluginResult<Vec<(String, String)>> {
        let params = vec![file.to_val()];
        let value = self.invoke_export(
            COLUMNS_INTERFACE,
            "get-properties",
            params,
            cap,
            timeout,
            cancel.cloned(),
        )?;
        decode_properties_result(value)
    }

    /// 调用 `arke:plugin/search@1.0.0` 的 `query` 导出（旧式纯文本命中）。
    pub fn query(
        &self,
        text: &str,
        scope: Option<&str>,
        cap: &ScopedCap,
        timeout: Duration,
        cancel: Option<&Arc<AtomicBool>>,
    ) -> PluginResult<Vec<String>> {
        let params = vec![
            Val::String(text.to_owned()),
            Val::Option(scope.map(|s| Box::new(Val::String(s.to_owned())))),
        ];
        let value = self.invoke_export(
            SEARCH_INTERFACE,
            "query",
            params,
            cap,
            timeout,
            cancel.cloned(),
        )?;
        let inner = result_ok_inner(value, "query")?;
        val_string_list(inner, "query", "命中列表")
    }

    /// 调用 `arke:plugin/search@1.0.0` 的 `query-hits` 导出。
    ///
    /// `provider_id` 作为 WIT 的 `scope` 传给插件；超时/取消/熔断沿用统一机制。
    pub fn query_hits(
        &self,
        text: &str,
        provider_id: Option<&str>,
        cap: &ScopedCap,
        timeout: Duration,
        cancel: Option<&Arc<AtomicBool>>,
    ) -> PluginResult<Vec<SearchHit>> {
        let params = vec![
            Val::String(text.to_owned()),
            Val::Option(provider_id.map(|id| Box::new(Val::String(id.to_owned())))),
        ];
        let value = self.invoke_export(
            SEARCH_INTERFACE,
            "query-hits",
            params,
            cap,
            timeout,
            cancel.cloned(),
        )?;
        decode_search_hits_result(value)
    }

    /// 调用 `arke:plugin/search@1.0.0` 的 `run-command` 导出（无上下文）。
    pub fn run_command(
        &self,
        cmd_id: &str,
        cap: &ScopedCap,
        timeout: Duration,
        cancel: Option<&Arc<AtomicBool>>,
    ) -> PluginResult<()> {
        let params = vec![Val::String(cmd_id.to_owned())];
        let value = self.invoke_export(
            SEARCH_INTERFACE,
            "run-command",
            params,
            cap,
            timeout,
            cancel.cloned(),
        )?;
        unit_result(value, "run-command")
    }

    /// 调用 `arke:plugin/search@1.0.0` 的 `run-command-context` 导出。
    ///
    /// `dir` 为当前目录，`selected` 为选中路径，`surface` 为调用面（`workspace` / `file-list` / `search`）。
    pub fn run_command_context(
        &self,
        cmd_id: &str,
        dir: &str,
        selected: &[String],
        surface: &str,
        cap: &ScopedCap,
        timeout: Duration,
        cancel: Option<&Arc<AtomicBool>>,
    ) -> PluginResult<String> {
        let params = vec![
            Val::String(cmd_id.to_owned()),
            Val::String(dir.to_owned()),
            Val::List(selected.iter().cloned().map(Val::String).collect()),
            Val::String(surface.to_owned()),
        ];
        let value = self.invoke_export(
            SEARCH_INTERFACE,
            "run-command-context",
            params,
            cap,
            timeout,
            cancel.cloned(),
        )?;
        decode_string_result(value, "run-command-context")
    }

    /// 调用 `arke:plugin/search@1.0.0` 的 `match-filter` 导出。
    pub fn match_filter(
        &self,
        file: &FileRef,
        cap: &ScopedCap,
        timeout: Duration,
        cancel: Option<&Arc<AtomicBool>>,
    ) -> PluginResult<bool> {
        let params = vec![file.to_val()];
        let value = self.invoke_export(
            SEARCH_INTERFACE,
            "match-filter",
            params,
            cap,
            timeout,
            cancel.cloned(),
        )?;
        match value {
            Val::Bool(matched) => Ok(matched),
            other => Err(PluginError::InvalidComponent(format!(
                "match-filter 的返回值不是 bool：{other:?}"
            ))),
        }
    }

    /// 批量调用 `match-filter`：每个文件独立一次调用，取消后立即停止。
    pub fn match_filter_batch(
        &self,
        files: &[FileRef],
        cap: &ScopedCap,
        timeout: Duration,
        cancel: Option<&Arc<AtomicBool>>,
    ) -> PluginResult<Vec<bool>> {
        let mut out = Vec::with_capacity(files.len());
        for file in files {
            if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
                return Err(PluginError::Cancelled("批量过滤已取消".to_owned()));
            }
            out.push(self.match_filter(file, cap, timeout, cancel)?);
        }
        Ok(out)
    }

    /// 调用 `arke:plugin/search@1.0.0` 的 `extract-text` 导出。
    ///
    /// 输出超过 [`MAX_EXTRACT_TEXT_BYTES`] 视为失败，避免大文本占用宿主内存。
    pub fn extract_text(
        &self,
        file: &FileRef,
        cap: &ScopedCap,
        timeout: Duration,
        cancel: Option<&Arc<AtomicBool>>,
    ) -> PluginResult<String> {
        let params = vec![file.to_val()];
        let value = self.invoke_export(
            SEARCH_INTERFACE,
            "extract-text",
            params,
            cap,
            timeout,
            cancel.cloned(),
        )?;
        let text = decode_string_result(value, "extract-text")?;
        if text.len() > MAX_EXTRACT_TEXT_BYTES {
            return Err(PluginError::Guest(format!(
                "extract-text 输出 {} 字节超过上限 {MAX_EXTRACT_TEXT_BYTES}",
                text.len()
            )));
        }
        Ok(text)
    }

    /// 调用 `arke:plugin/ui@1.0.0` 的 `render-panel` 导出，返回安全校验后的 UI 响应。
    ///
    /// `ctx_json` 为宿主推送的只读上下文摘要 JSON；插件返回字符串后经
    /// [`crate::ui::parse_ui_response`] 校验（节点数、深度、索引与字段白名单）。
    pub fn render_panel(
        &self,
        panel_id: &str,
        ctx_json: &str,
        cap: &ScopedCap,
        timeout: Duration,
        cancel: Option<&Arc<AtomicBool>>,
    ) -> PluginResult<crate::ui::UiResponse> {
        let params = vec![
            Val::String(panel_id.to_owned()),
            Val::String(ctx_json.to_owned()),
        ];
        let value = self.invoke_export(
            UI_INTERFACE,
            "render-panel",
            params,
            cap,
            timeout,
            cancel.cloned(),
        )?;
        let text = decode_string_result(value, "render-panel")?;
        crate::ui::parse_ui_response(&text)
    }

    /// 调用 `arke:plugin/ui@1.0.0` 的 `handle-event` 导出，返回安全校验后的 UI 响应。
    ///
    /// `event_json` 为宿主序列化的 [`crate::ui::UiEvent`]。
    pub fn handle_event(
        &self,
        panel_id: &str,
        event_json: &str,
        cap: &ScopedCap,
        timeout: Duration,
        cancel: Option<&Arc<AtomicBool>>,
    ) -> PluginResult<crate::ui::UiResponse> {
        let params = vec![
            Val::String(panel_id.to_owned()),
            Val::String(event_json.to_owned()),
        ];
        let value = self.invoke_export(
            UI_INTERFACE,
            "handle-event",
            params,
            cap,
            timeout,
            cancel.cloned(),
        )?;
        let text = decode_string_result(value, "handle-event")?;
        crate::ui::parse_ui_response(&text)
    }

    /// 调用 `arke:plugin/hooks@1.0.0` 的 `on-event` 导出（无返回值）。
    ///
    /// `event_json` 为事件名与细节的 JSON 文本；钩子调用失败由调用方记录日志并计入熔断。
    pub fn on_event(
        &self,
        event_json: &str,
        cap: &ScopedCap,
        timeout: Duration,
        cancel: Option<&Arc<AtomicBool>>,
    ) -> PluginResult<()> {
        let params = vec![Val::String(event_json.to_owned())];
        self.invoke_export_unit(
            HOOKS_INTERFACE,
            "on-event",
            params,
            cap,
            timeout,
            cancel.cloned(),
        )
    }

    /// 调用可选导出接口中的函数；缺失导出返回 [`PluginError::MissingExport`]。
    fn invoke_export(
        &self,
        interface: &str,
        function: &str,
        params: Vec<Val>,
        cap: &ScopedCap,
        timeout: Duration,
        cancel: Option<Arc<AtomicBool>>,
    ) -> PluginResult<Val> {
        let result =
            self.invoke_export_inner(interface, function, &params, cap, timeout, cancel, 1);
        match &result {
            Ok(_) => self.breaker.record_success(),
            Err(PluginError::MissingExport(_)) => {}
            Err(_) => self.breaker.record_failure(),
        }
        result.map(|values| values.into_iter().next().unwrap_or(Val::Bool(false)))
    }

    /// 调用无返回值的可选导出函数；成功不产出值，失败同样计入熔断。
    fn invoke_export_unit(
        &self,
        interface: &str,
        function: &str,
        params: Vec<Val>,
        cap: &ScopedCap,
        timeout: Duration,
        cancel: Option<Arc<AtomicBool>>,
    ) -> PluginResult<()> {
        let result =
            self.invoke_export_inner(interface, function, &params, cap, timeout, cancel, 0);
        match &result {
            Ok(_) => self.breaker.record_success(),
            Err(PluginError::MissingExport(_)) => {}
            Err(_) => self.breaker.record_failure(),
        }
        result.map(|_| ())
    }

    fn invoke_export_inner(
        &self,
        interface: &str,
        function: &str,
        params: &[Val],
        cap: &ScopedCap,
        timeout: Duration,
        cancel: Option<Arc<AtomicBool>>,
        result_count: usize,
    ) -> PluginResult<Vec<Val>> {
        let (mut store, _context, flags) = self.prepare_call(cap, timeout, cancel)?;
        let linker = self.new_linker()?;
        let instance = match linker.instantiate(&mut store, &self.component) {
            Ok(instance) => instance,
            // 实例化期间 epoch 回调可能已命中取消/超时：走 map_trap，避免被误报为 InvalidComponent。
            Err(e) if flags.triggered() => return Err(flags.map_trap(e)),
            Err(e) => return Err(PluginError::InvalidComponent(format!("{e:?}"))),
        };
        let iface_idx = instance
            .get_export_index(&mut store, None, interface)
            .ok_or_else(|| PluginError::MissingExport(interface.to_owned()))?;
        let func_idx = instance
            .get_export_index(&mut store, Some(&iface_idx), function)
            .ok_or_else(|| PluginError::MissingExport(format!("{interface}#{function}")))?;
        let func = instance
            .get_func(&mut store, func_idx)
            .ok_or_else(|| PluginError::MissingExport(format!("{interface}#{function}")))?;
        // 结果槽预填占位值（lift 会覆盖）；无返回值导出用空切片。
        let mut results: Vec<Val> = vec![Val::Bool(false); result_count];
        func.call(&mut store, params, &mut results)
            .map_err(|e| flags.map_trap(e))?;
        Ok(results)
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

/// 一次调用的失败标志：trap 后用于区分取消 / 超时 / 内存超限。
struct CallFlags {
    memory_denied: Arc<AtomicBool>,
    cancelled: Arc<AtomicBool>,
    timed_out: Arc<AtomicBool>,
}

impl CallFlags {
    /// 是否已触发取消 / 超时 / 内存超限（epoch 回调可能在实例化期间就命中）。
    fn triggered(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
            || self.timed_out.load(Ordering::SeqCst)
            || self.memory_denied.load(Ordering::SeqCst)
    }

    /// 把执行错误映射为语义化 [`PluginError`]。
    fn map_trap(&self, error: wasmtime::Error) -> PluginError {
        map_trap(
            error,
            self.memory_denied.load(Ordering::SeqCst),
            self.cancelled.load(Ordering::SeqCst),
            self.timed_out.load(Ordering::SeqCst),
        )
    }
}

/// 动作/预览调用使用的文件引用（与 WIT `file-ref` 同构）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileRef {
    /// 绝对路径。
    pub path: String,
    /// 显示名（文件名）。
    pub name: String,
    /// 文件大小（字节）。
    pub size: u64,
    /// 修改时间（Unix 秒）。
    pub mtime: u64,
    /// 是否为目录。
    pub is_dir: bool,
}

impl FileRef {
    /// 转为动态调用使用的 [`Val`]（字段名与 WIT 契约一致）。
    fn to_val(&self) -> Val {
        Val::Record(vec![
            ("path".to_owned(), Val::String(self.path.clone())),
            ("name".to_owned(), Val::String(self.name.clone())),
            ("size".to_owned(), Val::U64(self.size)),
            ("mtime".to_owned(), Val::U64(self.mtime)),
            ("is-dir".to_owned(), Val::Bool(self.is_dir)),
        ])
    }
}

/// 插件预览输出（与 WIT `preview-output` 同构）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviewRender {
    /// 输出类型（`text` / `markdown` / `svg` / `png` / `table` / `keyvalues` …）。
    pub kind: String,
    /// 标题（可空）。
    pub title: String,
    /// 文本 / Markdown 正文。
    pub text: Option<String>,
    /// SVG 文本。
    pub svg: Option<String>,
    /// PNG 字节。
    pub png: Option<Vec<u8>>,
}

/// 搜索命中项（与 WIT `search-hit` record 同构）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchHit {
    /// 主标题。
    pub title: String,
    /// 副标题（路径、说明等）。
    pub subtitle: String,
    /// 图标名（宿主的语义图标名，可空）。
    pub icon: String,
    /// 命中类型：`"path"` 表示本地路径，`"action"` 表示执行插件命令。
    pub kind: String,
    /// `kind = "path"` 时的本地路径。
    pub path: Option<String>,
    /// `kind = "action"` 时的插件命令 ID。
    pub action_id: Option<String>,
    /// 附加负载（传给动作）。
    pub payload: Option<String>,
}

/// 文件状态徽章（与 WIT `badge` record 同构）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CellBadge {
    /// 徽章短文字。
    pub text: String,
    /// 语义色调：`neutral` / `info` / `success` / `warning` / `error`（宿主对未知值按 neutral 处理）。
    pub tone: String,
    /// 悬停提示（可空）。
    pub tooltip: String,
}

/// 单元格求值结果（与 WIT `cell-value` record 同构）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CellValue {
    /// 展示文本。
    pub display: String,
    /// 排序键（空时回退用 `display`）。
    pub sort: String,
    /// 可选徽章。
    pub badge: Option<CellBadge>,
}

/// 解码 `result<..., string>` 的 ok 内层值；err 映射为 [`PluginError::Guest`]。
fn result_ok_inner(value: Val, function: &str) -> PluginResult<Val> {
    match value {
        Val::Result(Ok(Some(inner))) => Ok(*inner),
        Val::Result(Err(Some(inner))) => match *inner {
            Val::String(message) => Err(PluginError::Guest(message)),
            other => Err(PluginError::Guest(format!("{other:?}"))),
        },
        Val::Result(Err(None)) => Err(PluginError::Guest(format!("{function} 返回了空错误"))),
        Val::Result(Ok(None)) => Err(PluginError::InvalidComponent(format!(
            "{function} 未返回结果"
        ))),
        other => Err(PluginError::InvalidComponent(format!(
            "{function} 的返回值类型不符：{other:?}"
        ))),
    }
}

/// 把 [`Val`] 解为字符串列表。
fn val_string_list(value: Val, function: &str, what: &str) -> PluginResult<Vec<String>> {
    let Val::List(items) = value else {
        return Err(PluginError::InvalidComponent(format!(
            "{function} 的{what}不是列表：{value:?}"
        )));
    };
    items
        .into_iter()
        .map(|item| match item {
            Val::String(text) => Ok(text),
            other => Err(PluginError::InvalidComponent(format!(
                "{function} 的{what}包含非字符串值：{other:?}"
            ))),
        })
        .collect()
}

/// 解码 `result<_, string>`（无 ok 负载），err 映射为 [`PluginError::Guest`]。
fn unit_result(value: Val, function: &str) -> PluginResult<()> {
    match value {
        Val::Result(Ok(None)) => Ok(()),
        Val::Result(Err(Some(inner))) => match *inner {
            Val::String(message) => Err(PluginError::Guest(message)),
            other => Err(PluginError::Guest(format!("{other:?}"))),
        },
        Val::Result(Err(None)) => Err(PluginError::Guest(format!("{function} 返回了空错误"))),
        other => Err(PluginError::InvalidComponent(format!(
            "{function} 的返回值类型不符：{other:?}"
        ))),
    }
}

/// 从 record 字段取可选字符串。
fn option_string_field(fields: &[(String, Val)], name: &str, what: &str) -> PluginResult<Option<String>> {
    match fields.iter().find(|(key, _)| key == name).map(|(_, v)| v) {
        Some(Val::Option(Some(inner))) => match inner.as_ref() {
            Val::String(text) => Ok(Some(text.clone())),
            other => Err(PluginError::InvalidComponent(format!(
                "{what}.{name} 不是字符串：{other:?}"
            ))),
        },
        Some(Val::Option(None)) | None => Ok(None),
        Some(other) => Err(PluginError::InvalidComponent(format!(
            "{what}.{name} 类型不符：{other:?}"
        ))),
    }
}

/// 解码 `result<list<search-hit>, string>` 返回值（`query-hits`）。
fn decode_search_hits_result(value: Val) -> PluginResult<Vec<SearchHit>> {
    const FUNCTION: &str = "query-hits";
    let inner = result_ok_inner(value, FUNCTION)?;
    let Val::List(items) = inner else {
        return Err(PluginError::InvalidComponent(format!(
            "{FUNCTION} 的返回值不是列表：{inner:?}"
        )));
    };
    items.into_iter().map(search_hit_from_val).collect()
}

/// 从 `search-hit` record 解出 [`SearchHit`]。
fn search_hit_from_val(value: Val) -> PluginResult<SearchHit> {
    let Val::Record(fields) = value else {
        return Err(PluginError::InvalidComponent(format!(
            "search-hit 不是 record：{value:?}"
        )));
    };
    let string_field = |name: &str| -> PluginResult<String> {
        match fields.iter().find(|(key, _)| key == name).map(|(_, v)| v) {
            Some(Val::String(text)) => Ok(text.clone()),
            Some(other) => Err(PluginError::InvalidComponent(format!(
                "search-hit.{name} 不是字符串：{other:?}"
            ))),
            None => Err(PluginError::InvalidComponent(format!(
                "search-hit 缺少字段 {name}"
            ))),
        }
    };
    Ok(SearchHit {
        title: string_field("title")?,
        subtitle: string_field("subtitle")?,
        icon: string_field("icon")?,
        kind: string_field("kind")?,
        path: option_string_field(&fields, "path", "search-hit")?,
        action_id: option_string_field(&fields, "action-id", "search-hit")?,
        payload: option_string_field(&fields, "payload", "search-hit")?,
    })
}

/// 解码 `result<list<list<string>>, string>` 返回值（`evaluate-columns`）。
fn decode_columns_result(value: Val) -> PluginResult<Vec<Vec<String>>> {
    const FUNCTION: &str = "evaluate-columns";
    let inner = result_ok_inner(value, FUNCTION)?;
    let Val::List(rows) = inner else {
        return Err(PluginError::InvalidComponent(format!(
            "{FUNCTION} 的返回值不是列表：{inner:?}"
        )));
    };
    rows.into_iter()
        .map(|row| val_string_list(row, FUNCTION, "行"))
        .collect()
}

/// 从 `cell-value` record 解出 [`CellValue`]。
fn cell_from_val(value: Val) -> PluginResult<CellValue> {
    let Val::Record(fields) = value else {
        return Err(PluginError::InvalidComponent(format!(
            "evaluate-cells 的单元格不是 record：{value:?}"
        )));
    };
    let field = |name: &str| {
        fields
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value)
    };
    let string_field = |name: &str| -> PluginResult<String> {
        match field(name) {
            Some(Val::String(text)) => Ok(text.clone()),
            Some(other) => Err(PluginError::InvalidComponent(format!(
                "cell-value.{name} 不是字符串：{other:?}"
            ))),
            None => Err(PluginError::InvalidComponent(format!(
                "cell-value 缺少字段 {name}"
            ))),
        }
    };
    let badge = match field("badge") {
        Some(Val::Option(Some(inner))) => Some(badge_from_val(inner.as_ref())?),
        Some(Val::Option(None)) | None => None,
        Some(other) => {
            return Err(PluginError::InvalidComponent(format!(
                "cell-value.badge 类型不符：{other:?}"
            )));
        }
    };
    Ok(CellValue {
        display: string_field("display")?,
        sort: string_field("sort")?,
        badge,
    })
}

/// 从 `badge` record 解出 [`CellBadge`]。
fn badge_from_val(value: &Val) -> PluginResult<CellBadge> {
    let Val::Record(fields) = value else {
        return Err(PluginError::InvalidComponent(format!(
            "badge 不是 record：{value:?}"
        )));
    };
    let string_field = |name: &str| -> PluginResult<String> {
        match fields.iter().find(|(key, _)| key == name) {
            Some((_, Val::String(text))) => Ok(text.clone()),
            Some((_, other)) => Err(PluginError::InvalidComponent(format!(
                "badge.{name} 不是字符串：{other:?}"
            ))),
            None => Err(PluginError::InvalidComponent(format!(
                "badge 缺少字段 {name}"
            ))),
        }
    };
    Ok(CellBadge {
        text: string_field("text")?,
        tone: string_field("tone")?,
        tooltip: string_field("tooltip")?,
    })
}

/// 解码 `result<list<list<cell-value>>, string>` 返回值（`evaluate-cells`）。
fn decode_cells_result(value: Val) -> PluginResult<Vec<Vec<CellValue>>> {
    const FUNCTION: &str = "evaluate-cells";
    let inner = result_ok_inner(value, FUNCTION)?;
    let Val::List(rows) = inner else {
        return Err(PluginError::InvalidComponent(format!(
            "{FUNCTION} 的返回值不是列表：{inner:?}"
        )));
    };
    rows.into_iter()
        .map(|row| match row {
            Val::List(cells) => cells.into_iter().map(cell_from_val).collect(),
            other => Err(PluginError::InvalidComponent(format!(
                "{FUNCTION} 的行不是列表：{other:?}"
            ))),
        })
        .collect()
}

/// 解码 `result<list<tuple<string, string>>, string>` 返回值（`get-properties`）。
fn decode_properties_result(value: Val) -> PluginResult<Vec<(String, String)>> {
    const FUNCTION: &str = "get-properties";
    let inner = result_ok_inner(value, FUNCTION)?;
    let Val::List(items) = inner else {
        return Err(PluginError::InvalidComponent(format!(
            "{FUNCTION} 的返回值不是列表：{inner:?}"
        )));
    };
    items
        .into_iter()
        .map(|item| match item {
            Val::Tuple(pair) => match pair.as_slice() {
                [Val::String(key), Val::String(value)] => Ok((key.clone(), value.clone())),
                other => Err(PluginError::InvalidComponent(format!(
                    "{FUNCTION} 的键值对不是两个字符串：{other:?}"
                ))),
            },
            other => Err(PluginError::InvalidComponent(format!(
                "{FUNCTION} 的项不是元组：{other:?}"
            ))),
        })
        .collect()
}

/// 解码 `result<string, string>` 返回值。
fn decode_string_result(value: Val, function: &str) -> PluginResult<String> {
    match value {
        Val::Result(Ok(Some(inner))) => match *inner {
            Val::String(text) => Ok(text),
            other => Err(PluginError::InvalidComponent(format!(
                "{function} 的返回值不是字符串：{other:?}"
            ))),
        },
        Val::Result(Err(Some(inner))) => match *inner {
            Val::String(message) => Err(PluginError::Guest(message)),
            other => Err(PluginError::Guest(format!("{other:?}"))),
        },
        Val::Result(Err(None)) => Err(PluginError::Guest(format!("{function} 返回了空错误"))),
        Val::Result(Ok(None)) => Err(PluginError::InvalidComponent(format!(
            "{function} 未返回结果"
        ))),
        other => Err(PluginError::InvalidComponent(format!(
            "{function} 的返回值类型不符：{other:?}"
        ))),
    }
}

/// 解码 `result<preview-output, string>` 返回值。
fn decode_preview_result(value: Val) -> PluginResult<PreviewRender> {
    match value {
        Val::Result(Ok(Some(inner))) => match *inner {
            Val::Record(fields) => preview_from_record(&fields),
            other => Err(PluginError::InvalidComponent(format!(
                "render-preview 的返回值不是 record：{other:?}"
            ))),
        },
        Val::Result(Err(Some(inner))) => match *inner {
            Val::String(message) => Err(PluginError::Guest(message)),
            other => Err(PluginError::Guest(format!("{other:?}"))),
        },
        Val::Result(Err(None)) => Err(PluginError::Guest(
            "render-preview 返回了空错误".to_owned(),
        )),
        Val::Result(Ok(None)) => Err(PluginError::InvalidComponent(
            "render-preview 未返回结果".to_owned(),
        )),
        other => Err(PluginError::InvalidComponent(format!(
            "render-preview 的返回值类型不符：{other:?}"
        ))),
    }
}

/// 从 `preview-output` record 字段解出 [`PreviewRender`]。
fn preview_from_record(fields: &[(String, Val)]) -> PluginResult<PreviewRender> {
    let field = |name: &str| {
        fields
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value)
    };
    let string_field = |name: &str| -> PluginResult<String> {
        match field(name) {
            Some(Val::String(text)) => Ok(text.clone()),
            Some(other) => Err(PluginError::InvalidComponent(format!(
                "preview-output.{name} 不是字符串：{other:?}"
            ))),
            None => Err(PluginError::InvalidComponent(format!(
                "preview-output 缺少字段 {name}"
            ))),
        }
    };
    let optional_string = |name: &str| -> PluginResult<Option<String>> {
        match field(name) {
            Some(Val::Option(Some(inner))) => match inner.as_ref() {
                Val::String(text) => Ok(Some(text.clone())),
                other => Err(PluginError::InvalidComponent(format!(
                    "preview-output.{name} 不是字符串：{other:?}"
                ))),
            },
            Some(Val::Option(None)) | None => Ok(None),
            Some(other) => Err(PluginError::InvalidComponent(format!(
                "preview-output.{name} 类型不符：{other:?}"
            ))),
        }
    };
    let png = match field("png") {
        Some(Val::Option(Some(inner))) => match inner.as_ref() {
            Val::List(items) => {
                let mut bytes = Vec::with_capacity(items.len());
                for item in items {
                    match item {
                        Val::U8(byte) => bytes.push(*byte),
                        other => {
                            return Err(PluginError::InvalidComponent(format!(
                                "preview-output.png 包含非字节值：{other:?}"
                            )));
                        }
                    }
                }
                Some(bytes)
            }
            other => {
                return Err(PluginError::InvalidComponent(format!(
                    "preview-output.png 不是字节列表：{other:?}"
                )));
            }
        },
        Some(Val::Option(None)) | None => None,
        Some(other) => {
            return Err(PluginError::InvalidComponent(format!(
                "preview-output.png 类型不符：{other:?}"
            )));
        }
    };
    Ok(PreviewRender {
        kind: string_field("kind")?,
        title: string_field("title")?,
        text: optional_string("text")?,
        svg: optional_string("svg")?,
        png,
    })
}

/// 在 `dir` 下创建不重名的文件 `name`（重名时 `name (2).ext` 递增），返回最终路径。
fn write_unique(dir: &Path, name: &str, data: &[u8]) -> std::io::Result<PathBuf> {
    use std::io::Write as _;
    let stem = Path::new(name)
        .file_stem()
        .map_or_else(|| name.to_owned(), |s| s.to_string_lossy().into_owned());
    let ext = Path::new(name)
        .extension()
        .map(|e| e.to_string_lossy().into_owned());
    for ix in 0..1000u32 {
        let file_name = if ix == 0 {
            name.to_owned()
        } else if let Some(ext) = &ext {
            let n = ix + 1;
            format!("{stem} ({n}).{ext}")
        } else {
            let n = ix + 1;
            format!("{stem} ({n})")
        };
        let candidate = dir.join(&file_name);
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(mut file) => {
                file.write_all(data)?;
                return Ok(candidate);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "同名文件过多",
    ))
}

/// 与 `target` 同目录、不覆盖已有文件的 `.bak` 路径（`x.bak`、`x.bak.1` …）。
fn unique_backup_path(target: &Path) -> Result<PathBuf, String> {
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(|| format!("`{}` 没有文件名", target.display()))?;
    let parent = target
        .parent()
        .ok_or_else(|| format!("`{}` 没有父目录", target.display()))?;
    let first = parent.join(format!("{name}.bak"));
    if !first.exists() {
        return Ok(first);
    }
    for ix in 1..1000u32 {
        let candidate = parent.join(format!("{name}.bak.{ix}"));
        if !candidate.exists() {
            return Ok(candidate);
        }
    }
    Err(format!("`{name}` 的备份名已用尽"))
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

    fn create_sibling(&mut self, dir: String, name: String, data: Vec<u8>) -> Result<String, String> {
        self.host_create_sibling(&dir, &name, &data)
    }

    fn commit_atomic_replace(
        &mut self,
        target: String,
        data: Vec<u8>,
        backup: bool,
    ) -> Result<(), String> {
        self.host_commit_atomic_replace(&target, &data, backup)
    }
}

impl CallState {
    /// 新建同目录兄弟文件：目录须是某个已授权文件（读或写）的父目录，自动避让重名。
    fn host_create_sibling(&self, dir: &str, name: &str, data: &[u8]) -> Result<String, String> {
        if !self.context.cap.fs_create_sibling {
            return Err("权限拒绝：未授权 fs_create_sibling".to_owned());
        }
        let dir_path = sandbox::canonicalize_existing(Path::new(dir))
            .map_err(|e| format!("目录 `{dir}` 无效：{e}"))?;
        if !dir_path.is_dir() {
            return Err(format!("`{dir}` 不是目录"));
        }
        let authorized = self
            .context
            .cap
            .fs_read
            .iter()
            .chain(self.context.cap.fs_write.iter())
            .filter_map(|path| path.parent())
            .any(|parent| parent == dir_path);
        if !authorized {
            return Err(format!("权限拒绝：目录 `{dir}` 不在授权范围内"));
        }
        let name = sandbox::sanitize_file_name(name).map_err(|e| e.to_string())?;
        let path =
            write_unique(&dir_path, &name, data).map_err(|e| format!("新建文件失败：{e}"))?;
        Ok(path.to_string_lossy().into_owned())
    }

    /// 原子替换已授权的选中文件；`backup` 为真时先把原文件改名为不冲突的 `.bak`。
    fn host_commit_atomic_replace(
        &self,
        target: &str,
        data: &[u8],
        backup: bool,
    ) -> Result<(), String> {
        let target_path = sandbox::canonicalize_existing(Path::new(target))
            .map_err(|e| format!("路径 `{target}` 无效：{e}"))?;
        if !self.context.cap.allows_write(&target_path) {
            return Err(format!("权限拒绝：不允许写入 `{target}`"));
        }
        let bak = if backup {
            let bak = unique_backup_path(&target_path)?;
            std::fs::rename(&target_path, &bak)
                .map_err(|e| format!("备份 `{target}` 失败：{e}"))?;
            Some(bak)
        } else {
            None
        };
        if let Err(e) = atomic_replace(&target_path, data) {
            if let Some(bak) = &bak {
                let _ = std::fs::rename(bak, &target_path);
            }
            return Err(format!("原子替换 `{target}` 失败：{e}"));
        }
        Ok(())
    }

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

    fn call_state_for(
        dir: &tempfile::TempDir,
        cap: ScopedCap,
    ) -> PluginResult<CallState> {
        let context = Arc::new(CallContext {
            plugin_id: "com.arke.test".to_owned(),
            data_dir: dir.path().to_path_buf(),
            cap,
            records: Mutex::new(Vec::new()),
        });
        Ok(CallState {
            wasi: sandbox::build_wasi_ctx(dir.path(), false)?,
            table: ResourceTable::new(),
            limiter: PluginLimiter::new(64 * 1024, Arc::new(AtomicBool::new(false))),
            context,
        })
    }

    #[test]
    fn create_sibling_requires_permission_and_avoids_collisions() -> PluginResult<()> {
        let dir = tempfile::tempdir()?;
        let existing = dir.path().join("a.txt");
        std::fs::write(&existing, b"orig")?;
        let canonical = std::fs::canonicalize(&existing)?;
        let dir_str = dir.path().to_string_lossy().into_owned();

        // 未授权 fs_create_sibling：拒绝。
        let denied = call_state_for(&dir, ScopedCap::default())?;
        assert!(denied.host_create_sibling(&dir_str, "b.txt", b"x").is_err());

        // 合法授权：重名自动避让（a (2).txt），原文件不被覆盖。
        let state = call_state_for(
            &dir,
            ScopedCap {
                fs_create_sibling: true,
                fs_read: vec![canonical],
                ..ScopedCap::default()
            },
        )?;
        let created = state
            .host_create_sibling(&dir_str, "a.txt", b"new")
            .map_err(PluginError::Guest)?;
        assert!(created.ends_with("a (2).txt"), "{created}");
        assert_eq!(std::fs::read(&created)?, b"new");
        assert_eq!(std::fs::read(&existing)?, b"orig");
        let second = state
            .host_create_sibling(&dir_str, "a.txt", b"newer")
            .map_err(PluginError::Guest)?;
        assert!(second.ends_with("a (3).txt"), "{second}");

        // 非法文件名与未授权目录都拒绝。
        assert!(state.host_create_sibling(&dir_str, "../evil", b"x").is_err());
        assert!(state.host_create_sibling(&dir_str, "sub/x.txt", b"x").is_err());
        let other = tempfile::tempdir()?;
        assert!(
            state
                .host_create_sibling(&other.path().to_string_lossy(), "b.txt", b"x")
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn commit_atomic_replace_backs_up_and_guards_write() -> PluginResult<()> {
        let dir = tempfile::tempdir()?;
        let target = dir.path().join("data.bin");
        std::fs::write(&target, b"old")?;
        let canonical = std::fs::canonicalize(&target)?;
        let target_str = canonical.to_string_lossy().into_owned();
        let state = call_state_for(
            &dir,
            ScopedCap {
                fs_write: vec![canonical],
                ..ScopedCap::default()
            },
        )?;

        // 带备份替换：目标更新，原内容进 data.bin.bak。
        state
            .host_commit_atomic_replace(&target_str, b"new", true)
            .map_err(PluginError::Guest)?;
        assert_eq!(std::fs::read(&target)?, b"new");
        assert_eq!(std::fs::read(dir.path().join("data.bin.bak"))?, b"old");

        // 再次替换（不备份）：不覆盖已有 .bak，内容直接更新。
        state
            .host_commit_atomic_replace(&target_str, b"newer", false)
            .map_err(PluginError::Guest)?;
        assert_eq!(std::fs::read(&target)?, b"newer");
        assert_eq!(std::fs::read(dir.path().join("data.bin.bak"))?, b"old");

        // 未授权的目标拒绝写入。
        let other = dir.path().join("other.bin");
        std::fs::write(&other, b"x")?;
        assert!(
            state
                .host_commit_atomic_replace(&other.to_string_lossy(), b"y", false)
                .is_err()
        );
        assert_eq!(std::fs::read(&other)?, b"x");
        Ok(())
    }

    #[test]
    fn preview_render_decodes_val_record() -> PluginResult<()> {
        let value = Val::Result(Ok(Some(Box::new(Val::Record(vec![
            ("kind".to_owned(), Val::String("text".to_owned())),
            ("title".to_owned(), Val::String("T".to_owned())),
            (
                "text".to_owned(),
                Val::Option(Some(Box::new(Val::String("hi".to_owned())))),
            ),
            ("svg".to_owned(), Val::Option(None)),
            (
                "png".to_owned(),
                Val::Option(Some(Box::new(Val::List(vec![Val::U8(1), Val::U8(2)])))),
            ),
        ])))));
        let render = decode_preview_result(value)?;
        assert_eq!(render.kind, "text");
        assert_eq!(render.title, "T");
        assert_eq!(render.text.as_deref(), Some("hi"));
        assert_eq!(render.svg, None);
        assert_eq!(render.png, Some(vec![1, 2]));

        // 插件返回 err 字符串：映射为 Guest 错误。
        let err = Val::Result(Err(Some(Box::new(Val::String("boom".to_owned())))));
        assert!(matches!(decode_preview_result(err), Err(PluginError::Guest(_))));
        Ok(())
    }

    #[test]
    fn decode_cells_and_properties_results() -> PluginResult<()> {
        let badge = Val::Record(vec![
            ("text".to_owned(), Val::String("OK".to_owned())),
            ("tone".to_owned(), Val::String("success".to_owned())),
            ("tooltip".to_owned(), Val::String("checked".to_owned())),
        ]);
        let cell = Val::Record(vec![
            ("display".to_owned(), Val::String("12 KB".to_owned())),
            ("sort".to_owned(), Val::String("12".to_owned())),
            ("badge".to_owned(), Val::Option(Some(Box::new(badge)))),
        ]);
        let plain = Val::Record(vec![
            ("display".to_owned(), Val::String("x".to_owned())),
            ("sort".to_owned(), Val::String(String::new())),
            ("badge".to_owned(), Val::Option(None)),
        ]);
        let value = Val::Result(Ok(Some(Box::new(Val::List(vec![Val::List(vec![
            cell, plain,
        ])])))));
        let rows = decode_cells_result(value)?;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].len(), 2);
        assert_eq!(rows[0][0].display, "12 KB");
        assert_eq!(rows[0][0].sort, "12");
        assert_eq!(
            rows[0][0].badge,
            Some(CellBadge {
                text: "OK".to_owned(),
                tone: "success".to_owned(),
                tooltip: "checked".to_owned(),
            })
        );
        assert_eq!(rows[0][1].badge, None);

        let props = Val::Result(Ok(Some(Box::new(Val::List(vec![Val::Tuple(vec![
            Val::String("Layer".to_owned()),
            Val::String("TOP".to_owned()),
        ])])))));
        let decoded = decode_properties_result(props)?;
        assert_eq!(decoded, vec![("Layer".to_owned(), "TOP".to_owned())]);

        // 纯文本列解码。
        let cols = Val::Result(Ok(Some(Box::new(Val::List(vec![Val::List(vec![
            Val::String("a".to_owned()),
            Val::String("b".to_owned()),
        ])])))));
        assert_eq!(decode_columns_result(cols)?, vec![vec!["a", "b"]]);

        // err 字符串映射为 Guest 错误。
        let err = Val::Result(Err(Some(Box::new(Val::String("bad".to_owned())))));
        assert!(matches!(decode_cells_result(err), Err(PluginError::Guest(_))));
        Ok(())
    }
}
