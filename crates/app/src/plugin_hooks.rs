//! 生命周期事件钩子：有界队列总线、专用分发线程与 100ms 尾节流合并。
//!
//! UI 线程只做非阻塞入队（`try_send`，队满丢最旧）；后台分发线程逐个调用已启用且声明了
//! 订阅的插件 `on-event`（每个钩子 1s 超时），失败只记录日志并计入插件熔断，绝不反馈为
//! 文件操作失败或阻塞导航 / 列表渲染路径。

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use arke_plugins::manifest::Manifest;
use arke_plugins::watcher::MANIFEST_FILE;
use arke_plugins::{HOOK_CALL_TIMEOUT, LoadedPlugin, LocalPluginLoader, PluginStore, ScopedCap};
use parking_lot::Mutex;
use serde_json::{Value, json};

use crate::plugins::PluginService;

/// 事件队列容量：队满时丢弃最旧事件。
pub(crate) const HOOK_QUEUE_CAPACITY: usize = 256;
/// 高频事件（目录 / 选区变化）的尾节流窗口。
pub(crate) const HOOK_THROTTLE: Duration = Duration::from_millis(100);

/// 一次已尝试的钩子投递（供测试与诊断观察）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HookDelivery {
    /// 目标插件 ID。
    pub(crate) plugin_id: String,
    /// 事件名（如 `on_files_copied`）。
    pub(crate) event: String,
    /// 调用是否成功（缺失导出 / 返回错误 / 超时均记 `false`）。
    pub(crate) ok: bool,
}

/// 总线内传递的事件消息：事件名 + 已序列化的 JSON 负载。
#[derive(Clone, Debug)]
struct HookMessage {
    event: String,
    payload: String,
}

/// 钩子分发的后台上下文：直接持有存储与加载器，不依赖全局服务。
struct HookDispatcher {
    store: Arc<PluginStore>,
    loader: Arc<LocalPluginLoader>,
    deliveries: Arc<Mutex<Vec<HookDelivery>>>,
    /// 每个插件复用一个 [`LoadedPlugin`]（保留熔断计数，跨事件生效）。
    loaded: Mutex<HashMap<String, (String, Arc<LoadedPlugin>)>>,
}

impl HookDispatcher {
    /// 按插件 ID / 版本取缓存实例，缺失或版本变化时重新加载。
    fn plugin_for(&self, id: &str, version: &str, dir: &std::path::Path) -> Option<Arc<LoadedPlugin>> {
        {
            let guard = self.loaded.lock();
            if let Some((cached_version, plugin)) = guard.get(id)
                && cached_version == version
            {
                return Some(Arc::clone(plugin));
            }
        }
        match self.loader.load_plugin_dir(dir) {
            Ok(plugin) => {
                let plugin = Arc::new(plugin);
                self.loaded
                    .lock()
                    .insert(id.to_owned(), (version.to_owned(), Arc::clone(&plugin)));
                Some(plugin)
            }
            Err(err) => {
                log::warn!("loading plugin {id} for hook dispatch: {err}");
                None
            }
        }
    }

    /// 把事件分发给所有已启用且订阅了该事件的插件。
    #[allow(
        clippy::too_many_lines,
        reason = "manifest matching, plugin cache and hook invocation in one linear pass"
    )]
    fn dispatch(&self, message: &HookMessage) {
        let installed = self.store.installed_all().unwrap_or_default();
        for record in installed {
            if !record.enabled {
                continue;
            }
            let dir = if let Some(dev) = &record.dev_dir {
                dev.clone()
            } else {
                let Some(dir) = self.store.plugin_dir(&record.id) else {
                    continue;
                };
                dir
            };
            let Ok(text) = std::fs::read_to_string(dir.join(MANIFEST_FILE)) else {
                continue;
            };
            let Ok(manifest) = Manifest::from_toml_str(&text) else {
                continue;
            };
            // 订阅与权限双重校验：未声明 hooks 权限的清单不会收到任何事件。
            if !manifest.permissions.hooks
                || !manifest
                    .contributions
                    .hooks
                    .iter()
                    .any(|hook| hook == &message.event)
            {
                continue;
            }
            let Some(plugin) = self.plugin_for(&record.id, &record.version, &dir) else {
                continue;
            };
            let outcome = plugin.on_event(
                &message.payload,
                &ScopedCap::default(),
                HOOK_CALL_TIMEOUT,
                None,
            );
            let ok = outcome.is_ok();
            if let Err(err) = &outcome {
                log::warn!(
                    "plugin hook {} for {} failed: {err}",
                    message.event,
                    record.id
                );
            }
            self.deliveries.lock().push(HookDelivery {
                plugin_id: record.id,
                event: message.event.clone(),
                ok,
            });
        }
    }
}

/// 节流状态：记录各高频事件上次发送时间与待合并的最新事件。
#[derive(Default)]
struct ThrottleState {
    last_sent: HashMap<String, Instant>,
    pending: HashMap<String, HookMessage>,
    armed: bool,
}

/// 钩子事件总线：由 [`PluginService`] 持有，后台线程负责消费队列。
pub(crate) struct HookBus {
    tx: flume::Sender<HookMessage>,
    drain: flume::Receiver<HookMessage>,
    throttle: Mutex<ThrottleState>,
    #[cfg(test)]
    deliveries: Arc<Mutex<Vec<HookDelivery>>>,
    dropped: AtomicU64,
}

impl std::fmt::Debug for HookBus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HookBus")
            .field("queued", &self.tx.len())
            .field("dropped", &self.dropped.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

/// 是否为需要节流合并的高频事件。
fn is_throttled(event: &str) -> bool {
    matches!(event, "on_dir_changed" | "on_selection_changed")
}

impl HookBus {
    /// 创建总线并启动后台分发线程。
    pub(crate) fn start(
        store: Arc<PluginStore>,
        loader: Arc<LocalPluginLoader>,
    ) -> Arc<Self> {
        let deliveries = Arc::new(Mutex::new(Vec::new()));
        let dispatcher = HookDispatcher {
            store,
            loader,
            deliveries: Arc::clone(&deliveries),
            loaded: Mutex::new(HashMap::new()),
        };
        let (tx, rx) = flume::bounded::<HookMessage>(HOOK_QUEUE_CAPACITY);
        let drain = rx.clone();
        let bus = Arc::new(Self {
            tx,
            drain,
            throttle: Mutex::new(ThrottleState::default()),
            #[cfg(test)]
            deliveries,
            dropped: AtomicU64::new(0),
        });
        let _ = std::thread::Builder::new()
            .name("arke-plugin-hooks".to_owned())
            .spawn(move || {
                while let Ok(message) = rx.recv() {
                    dispatcher.dispatch(&message);
                }
            });
        bus
    }

    /// 非阻塞入队：队满时丢弃最旧事件（极端并发下仍可能丢弃本次）。
    fn send_raw(&self, message: HookMessage) {
        match self.tx.try_send(message) {
            Ok(()) => {}
            Err(flume::TrySendError::Full(message)) => {
                let _ = self.drain.try_recv();
                self.dropped.fetch_add(1, Ordering::Relaxed);
                if self.tx.try_send(message).is_err() {
                    self.dropped.fetch_add(1, Ordering::Relaxed);
                }
            }
            Err(flume::TrySendError::Disconnected(_)) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// 投递一个事件（非阻塞，可在 UI 线程调用）。
    ///
    /// `on_dir_changed` / `on_selection_changed` 在 100ms 窗口内的后续事件合并为窗口结束时
    /// 的一次尾投递（保留最新负载）。
    pub(crate) fn emit(self: &Arc<Self>, event: &str, data: Value) {
        let payload = json!({ "event": event, "data": data }).to_string();
        let message = HookMessage {
            event: event.to_owned(),
            payload,
        };
        if !is_throttled(event) {
            self.send_raw(message);
            return;
        }
        let now = Instant::now();
        let mut arm = false;
        {
            let mut state = self.throttle.lock();
            let due = state
                .last_sent
                .get(event)
                .map_or(now, |sent| *sent + HOOK_THROTTLE);
            let has_pending = state.pending.contains_key(event);
            if now >= due && !has_pending {
                state.last_sent.insert(event.to_owned(), now);
                drop(state);
                self.send_raw(message);
                return;
            }
            state.pending.insert(event.to_owned(), message);
            if !state.armed {
                state.armed = true;
                arm = true;
            }
            drop(state);
        }
        if arm {
            self.arm_flush();
        }
    }

    /// 启动一次性尾节流刷新线程。
    fn arm_flush(self: &Arc<Self>) {
        let bus = Arc::clone(self);
        let _ = std::thread::Builder::new()
            .name("arke-plugin-hook-throttle".to_owned())
            .spawn(move || {
                std::thread::sleep(HOOK_THROTTLE);
                bus.flush_throttled();
            });
    }

    /// 发送已到期的待合并事件；仍有未到期事件时再次定时。
    fn flush_throttled(self: &Arc<Self>) {
        let now = Instant::now();
        let mut out = Vec::new();
        let mut rearm = false;
        {
            let mut state = self.throttle.lock();
            let events: Vec<String> = state.pending.keys().cloned().collect();
            for event in events {
                let due = state
                    .last_sent
                    .get(&event)
                    .map_or(now, |sent| *sent + HOOK_THROTTLE);
                if now >= due
                    && let Some(message) = state.pending.remove(&event)
                {
                    state.last_sent.insert(event, now);
                    out.push(message);
                }
            }
            if state.pending.is_empty() {
                state.armed = false;
            } else {
                // 仍有待合并事件（窗口重叠）：保持 armed 并再等一个窗口。
                rearm = true;
            }
            drop(state);
        }
        for message in out {
            self.send_raw(message);
        }
        if rearm {
            self.arm_flush();
        }
    }

    /// 当前队列中待分发事件数（测试观察用）。
    #[cfg(test)]
    pub(crate) fn queue_len(&self) -> usize {
        self.tx.len()
    }

    /// 累计被丢弃（队满 / 断开）的事件数（测试观察用）。
    #[cfg(test)]
    pub(crate) fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// 已尝试的钩子投递记录（按时间顺序，测试观察用）。
    #[cfg(test)]
    pub(crate) fn deliveries(&self) -> Vec<HookDelivery> {
        self.deliveries.lock().clone()
    }
}

/// 把事件投递到全局插件服务（无服务时静默跳过）。
pub(crate) fn emit(cx: &gpui::App, event: &str, data: Value) {
    if let Some(service) = PluginService::global(cx) {
        service.emit_hook(event, data);
    }
}

/// Explorer 的钩子观察状态：记录上次渲染时的目录与选区签名。
#[derive(Default)]
pub(crate) struct ExplorerHookState {
    seen: Option<(Option<std::path::PathBuf>, Vec<String>)>,
}

impl crate::explorer::Explorer {
    /// 每次渲染前检查目录 / 选区变化并异步投递 `on_dir_changed` / `on_selection_changed`。
    ///
    /// 只做比较与入队，不阻塞渲染；首次观察只建立基线不投递。
    pub(crate) fn plugin_hook_tick(&mut self, cx: &gpui::App) {
        let dir = self.current_path().map(std::path::Path::to_path_buf);
        let mut names: Vec<String> = self
            .selection
            .names()
            .map(std::string::ToString::to_string)
            .collect();
        names.sort();
        let signature = (dir.clone(), names.clone());
        if self.plugin_hooks.seen.as_ref() == Some(&signature) {
            return;
        }
        let previous = self.plugin_hooks.seen.replace(signature);
        let Some((prev_dir, prev_names)) = previous else {
            return;
        };
        let dir_text = dir
            .as_deref()
            .map_or_else(String::new, |p| p.to_string_lossy().into_owned());
        let selected: Vec<String> = dir.as_deref().map_or_else(Vec::new, |base| {
            names
                .iter()
                .map(|name| base.join(name).to_string_lossy().into_owned())
                .collect()
        });
        if prev_dir != dir {
            let prev_text = prev_dir
                .as_deref()
                .map_or_else(String::new, |p| p.to_string_lossy().into_owned());
            emit(
                cx,
                "on_dir_changed",
                json!({ "dir": dir_text, "previous": prev_text }),
            );
        }
        if prev_names != names {
            emit(
                cx,
                "on_selection_changed",
                json!({ "dir": dir_text, "selected": selected }),
            );
        }
    }
}

#[cfg(test)]
impl HookBus {
    /// 测试用总线：不启动分发线程，返回接收端供断言队列内容。
    fn for_test() -> (Arc<Self>, flume::Receiver<HookMessage>) {
        let (tx, rx) = flume::bounded::<HookMessage>(HOOK_QUEUE_CAPACITY);
        let drain = rx.clone();
        let bus = Arc::new(Self {
            tx,
            drain,
            throttle: Mutex::new(ThrottleState::default()),
            deliveries: Arc::new(Mutex::new(Vec::new())),
            dropped: AtomicU64::new(0),
        });
        (bus, rx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 队满丢最旧：300 个事件进容量 256 的队列，丢掉最前面的 44 个，队首是第 44 个。
    #[test]
    fn bounded_queue_drops_oldest() {
        let (bus, rx) = HookBus::for_test();
        for seq in 0..300 {
            bus.emit("on_startup", json!({ "seq": seq }));
        }
        assert_eq!(bus.queue_len(), HOOK_QUEUE_CAPACITY);
        assert_eq!(bus.dropped(), 44);
        let first = rx.try_recv().expect("oldest surviving event");
        let payload: Value = serde_json::from_str(&first.payload).expect("payload json");
        assert_eq!(payload["event"], "on_startup");
        assert_eq!(payload["data"]["seq"], 44);
    }

    /// 100ms 尾节流合并：首事件立即发送，窗口内后续事件合并为一次尾投递且保留最新负载。
    #[test]
    fn throttle_coalesces_within_window_and_keeps_latest() {
        let (bus, rx) = HookBus::for_test();
        for seq in 0..20 {
            bus.emit("on_selection_changed", json!({ "seq": seq }));
        }
        assert_eq!(rx.len(), 1, "first event goes out immediately");
        let deadline = Instant::now() + Duration::from_secs(2);
        while rx.len() < 2 {
            assert!(Instant::now() < deadline, "timed out waiting for trailing event");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(rx.len(), 2, "window events coalesce into one trailing send");
        let _ = rx.try_recv().expect("first");
        let trailing = rx.try_recv().expect("trailing");
        let payload: Value = serde_json::from_str(&trailing.payload).expect("payload json");
        assert_eq!(payload["data"]["seq"], 19, "latest payload wins");
        // 非高频事件不入节流：直接入队。
        bus.emit("on_files_copied", json!({}));
        assert_eq!(rx.len(), 1);
    }
}
