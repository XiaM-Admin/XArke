# 子任务 5 技术设计：自定义列、徽章与属性卡片元数据

## 1. 列标识抽象与 Settings 向后兼容

- 现有 `prefs::Col` 为固定枚举。新增 `ColKey`:
  - `Builtin(Col)` — 序列化保持与现有 `settings.json` 完全一致的字符串（零破坏迁移）；
  - `Plugin { plugin_id: String, column_id: String }` — 序列化为 `"plugin:<plugin_id>:<column_id>"`。
- 渲染详情表头时，跳过当前未安装/未启用的 `ColKey::Plugin`，但不在设置里暴力删除，避免用户临时禁用插件后丢失自定义列宽与排序位。

## 2. 异步求值调度与 LRU 缓存

- 在 `Explorer` 新增 `PluginCellCache`（模仿 `LinkTargets`）：
  - 绑定 `(generation, version)`，目录变更即递增 generation 并置旧批次 `cancel: Arc<AtomicBool>`。
  - `CellKey = (PathBuf, u64 /* mtime */, u64 /* size */, PluginColumnKey)`，LRU 容量默认 8192 条，目录内仅对可见索引 `[visible_start.saturating_sub(32)..visible_end + 32]` 触发未命中条目批量请求。
  - 单次 WASM 调用返回 `Vec<CellResult { display: String, sort_key: SortValue, badge: Option<Badge> }>`，一次 FFI 跨边界覆盖整批行，避免逐行调用开销。

## 3. 属性卡片扩展

- `properties.rs` 在后台收集原生文件属性的同时，并发派发已启用且声明 `properties` 贡献点的插件查询（超时 1.5s），结果按插件名分组追加到属性卡片底部。
