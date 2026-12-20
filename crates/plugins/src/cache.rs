//! 扩展列/徽章求值结果的缓存与代际取消辅助。
//!
//! 缓存键固定为 `(path, mtime, size, plugin_id, plugin_version, col_id)`：
//! 文件被修改（mtime/大小变化）或插件升级后旧值自然失效，不会误用过期结果。
//! [`BatchGeneration`] 以 `(generation, version)` 标识当前列表批次，切换目录、刷新
//! 或离开时调用 [`BatchGeneration::cancel`] 即可取消仍在执行的旧批次。

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use parking_lot::Mutex;

/// 单元格缓存键：路径、修改时间、大小、插件 ID 与版本、列 ID。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CellKey {
    /// 条目绝对路径。
    pub path: String,
    /// 修改时间（Unix 秒）。
    pub mtime: u64,
    /// 文件大小（字节）。
    pub size: u64,
    /// 插件 ID。
    pub plugin_id: String,
    /// 插件版本（升级后旧缓存失效）。
    pub plugin_version: String,
    /// 列 ID 或徽章 ID。
    pub col_id: String,
}

impl CellKey {
    /// 构造缓存键。
    #[must_use]
    pub fn new(
        path: impl Into<String>,
        mtime: u64,
        size: u64,
        plugin_id: impl Into<String>,
        plugin_version: impl Into<String>,
        col_id: impl Into<String>,
    ) -> Self {
        Self {
            path: path.into(),
            mtime,
            size,
            plugin_id: plugin_id.into(),
            plugin_version: plugin_version.into(),
            col_id: col_id.into(),
        }
    }
}

/// 内部缓存状态：值附带最近访问序号，用于近似 LRU 淘汰。
struct CacheInner<V> {
    entries: HashMap<CellKey, (u64, V)>,
    tick: u64,
}

/// 带容量上限的线程安全 LRU 缓存。
#[derive(Debug)]
pub struct CellCache<V> {
    capacity: usize,
    inner: Mutex<CacheInner<V>>,
}

impl<V> std::fmt::Debug for CacheInner<V> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CacheInner")
            .field("len", &self.entries.len())
            .field("tick", &self.tick)
            .finish_non_exhaustive()
    }
}

impl<V: Clone> CellCache<V> {
    /// 创建容量为 `capacity`（至少 1）的缓存。
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            inner: Mutex::new(CacheInner {
                entries: HashMap::new(),
                tick: 0,
            }),
        }
    }

    /// 读取缓存；命中时刷新该键的最近访问序号。
    pub fn get(&self, key: &CellKey) -> Option<V> {
        let mut inner = self.inner.lock();
        inner.tick = inner.tick.saturating_add(1);
        let tick = inner.tick;
        let Some(entry) = inner.entries.get_mut(key) else {
            drop(inner);
            return None;
        };
        entry.0 = tick;
        let value = entry.1.clone();
        drop(inner);
        Some(value)
    }

    /// 写入缓存；超出容量时淘汰最久未使用的项。
    pub fn insert(&self, key: CellKey, value: V) {
        let mut inner = self.inner.lock();
        inner.tick = inner.tick.saturating_add(1);
        let tick = inner.tick;
        if let Some(entry) = inner.entries.get_mut(&key) {
            *entry = (tick, value);
            return;
        }
        if inner.entries.len() >= self.capacity
            && let Some(oldest) = inner
                .entries
                .iter()
                .min_by_key(|(_, (last, _))| *last)
                .map(|(k, _)| k.clone())
        {
            inner.entries.remove(&oldest);
        }
        inner.entries.insert(key, (tick, value));
    }

    /// 当前缓存项数量。
    #[must_use]
    pub fn len(&self) -> usize {
        self.inner.lock().entries.len()
    }

    /// 缓存是否为空。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.inner.lock().entries.is_empty()
    }

    /// 容量上限。
    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.capacity
    }

    /// 清空全部缓存项。
    pub fn clear(&self) {
        let mut inner = self.inner.lock();
        inner.entries.clear();
        inner.tick = 0;
    }
}

/// 批次取消令牌：携带 `(generation, version)` 与取消标志。
#[derive(Clone, Debug)]
pub struct BatchToken {
    /// 列表代际。
    pub generation: u64,
    /// 列表版本。
    pub version: u64,
    /// 内部批次序号（同一代际/版本的新批次也会让旧令牌失效）。
    token: u64,
    cancel: Arc<AtomicBool>,
}

impl BatchToken {
    /// 是否已被取消。
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    /// 获取可传给插件调用的取消标志。
    #[must_use]
    pub fn cancel_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.cancel)
    }
}

/// 内部状态：当前批次令牌。
#[derive(Debug, Default)]
struct BatchState {
    current: Option<BatchToken>,
    next_token: u64,
}

/// 按 `(generation, version)` 管理批次的代际取消器。
#[derive(Debug, Default)]
pub struct BatchGeneration {
    state: Mutex<BatchState>,
}

impl BatchGeneration {
    /// 创建空的取消器。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 开始新批次：取消上一批（无论代际/版本是否相同），返回当前批次令牌。
    pub fn begin(&self, generation: u64, version: u64) -> BatchToken {
        let mut state = self.state.lock();
        if let Some(previous) = state.current.take() {
            previous.cancel.store(true, Ordering::SeqCst);
        }
        state.next_token = state.next_token.wrapping_add(1);
        let token = BatchToken {
            generation,
            version,
            token: state.next_token,
            cancel: Arc::new(AtomicBool::new(false)),
        };
        state.current = Some(token.clone());
        token
    }

    /// 取消当前批次（离开目录、刷新、禁用/卸载插件时调用）。
    pub fn cancel(&self) {
        let mut state = self.state.lock();
        if let Some(previous) = state.current.take() {
            previous.cancel.store(true, Ordering::SeqCst);
        }
    }

    /// 令牌是否仍是当前批次且未被取消。
    #[must_use]
    pub fn is_current(&self, token: &BatchToken) -> bool {
        let state = self.state.lock();
        !token.is_cancelled()
            && state
                .current
                .as_ref()
                .is_some_and(|current| current.token == token.token)
    }

    /// 当前批次的 `(generation, version)`（用于判断是否需要开启新批次）。
    #[must_use]
    pub fn current_generation(&self) -> Option<(u64, u64)> {
        self.state
            .lock()
            .current
            .as_ref()
            .map(|token| (token.generation, token.version))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(name: &str, mtime: u64) -> CellKey {
        CellKey::new(name, mtime, 10, "com.arke.test", "0.1.0", "hash")
    }

    #[test]
    fn cache_hits_and_invalidates_on_changed_key() {
        let cache: CellCache<String> = CellCache::new(16);
        let k = key("a.dwg", 1);
        assert_eq!(cache.get(&k), None);
        cache.insert(k.clone(), "v1".to_owned());
        assert_eq!(cache.get(&k), Some("v1".to_owned()));
        // mtime 变化、大小变化、插件版本变化、列变化都不命中。
        assert_eq!(cache.get(&key("a.dwg", 2)), None);
        let mut larger = k.clone();
        larger.size = 11;
        assert_eq!(cache.get(&larger), None);
        let mut upgraded = k.clone();
        upgraded.plugin_version = "0.2.0".to_owned();
        assert_eq!(cache.get(&upgraded), None);
        let mut other_col = k;
        other_col.col_id = "size".to_owned();
        assert_eq!(cache.get(&other_col), None);
        assert_eq!(cache.len(), 1);
    }

    #[test]
    fn cache_evicts_least_recently_used() {
        let cache: CellCache<u32> = CellCache::new(2);
        let a = key("a", 1);
        let b = key("b", 1);
        let c = key("c", 1);
        cache.insert(a.clone(), 1);
        cache.insert(b.clone(), 2);
        // 访问 a 使其成为最近使用，插入 c 时淘汰 b。
        assert_eq!(cache.get(&a), Some(1));
        cache.insert(c.clone(), 3);
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.get(&a), Some(1));
        assert_eq!(cache.get(&b), None);
        assert_eq!(cache.get(&c), Some(3));
        cache.clear();
        assert_eq!(cache.len(), 0);
    }

    #[test]
    fn generation_cancels_previous_batches_on_change_or_leaving() {
        let gens = BatchGeneration::new();
        let first = gens.begin(1, 1);
        assert!(!first.is_cancelled());
        assert!(gens.is_current(&first));
        assert_eq!(gens.current_generation(), Some((1, 1)));
        // 同一代际的新版本：旧批次被取消。
        let second = gens.begin(1, 2);
        assert!(first.is_cancelled());
        assert!(!gens.is_current(&first));
        assert!(gens.is_current(&second));
        // 切换目录（generation 变化）：旧批次被取消。
        let third = gens.begin(2, 1);
        assert!(second.is_cancelled());
        assert!(gens.is_current(&third));
        // 显式取消（离开目录/刷新/卸载）：当前批次被取消。
        gens.cancel();
        assert!(third.is_cancelled());
        assert!(!gens.is_current(&third));
        assert_eq!(gens.current_generation(), None);
        // 取消标志可传给插件调用。
        let fourth = gens.begin(2, 1);
        let flag = fourth.cancel_flag();
        assert!(!flag.load(Ordering::SeqCst));
        gens.cancel();
        assert!(flag.load(Ordering::SeqCst));
    }
}