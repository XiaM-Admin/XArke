# 子任务 1 技术设计：WASM Component Model 核心宿主与安全沙箱

## 1. Crate 结构与依赖边界

- 新增 `crates/plugins`，依赖：`wasmtime`（`default-features = false`, features = `["component-model", "cranelift", "parallel-compilation", "runtime", "std"]`）、`wasmtime-wasi`、`serde`、`serde_json`、`toml`、`semver`、`parking_lot`、`thiserror`、`log`、`notify`、`sha2`。
- 禁止使用 `std::sync::{Mutex, RwLock}`，全部使用 `parking_lot`；对外暴露类型化 `PluginError`（`thiserror`）。

## 2. WIT v1 分层契约

```text
crates/plugins/wit/v1/
├── types.wit      # plugin-error, file-ref, permission, form-field, progress-update
├── host.wit       # log, notify, progress, clipboard, storage-get/set, http-fetch, atomic-write
├── actions.wit    # list-dynamic-actions?, run-action(action-id, files, form-values)
├── preview.wit    # render-preview(file, viewport) -> preview-output
├── columns.wit    # evaluate-columns(files, col-ids) -> list<row-values>, get-properties(file)
├── search.wit     # query(text, scope), run-command(cmd-id, ctx), match-filter(file), extract-text(file)
├── ui.wit         # render-panel(panel-id, ctx) -> ui-node, handle-event(panel-id, event)
├── hooks.wit      # on-event(fs-or-nav-event)
└── world.wit      # export init(); 按需可选实现各能力接口
```

> 说明：由于 Wasmtime Component Model 支持宿主按导出接口存在性探测（instance export lookup），单个插件只需实现自己清单中声明的接口，未声明接口无需导出。

## 3. 核心对象与数据流

- `PluginEngine`：进程级单例，持有 `wasmtime::Engine` + 后台 50ms epoch ticker 线程 + 编译产物缓存（基于 `plugin.wasm` SHA-256 缓存在 `%LOCALAPPDATA%\Xarke\plugins\cache\compiled\`，冷启动跳过 Cranelift 重编）。
- `PluginRuntime`：管理所有已加载插件的 `Arc<LoadedPlugin>`（元数据、授权集合、预编译 `Component`、熔断计数与 `PluginState`）。
- 每次调用流程：
  `权限校验 → 构造调用级 Store<PluginStoreState>（注入 ResourceLimiter + ScopedCap + epoch deadline）→ 后台线程池实例化并执行 → 映射结果/错误 → 更新熔断状态`。
- 路径逃逸防护：对所有私有存储路径和宿主文件输出路径执行 `canonicalize` + 前缀校验，拒绝符号链接、设备路径（`\\?\` 逃逸）与目录穿越。

## 4. 风险与回滚

- Cranelift 首次编译组件较慢：通过预编译缓存（`Component::serialize` / `deserialize` + 版本与引擎指纹校验）将二次启动加载压至毫秒级。
- 本子任务不改 `crates/app` 现有逻辑，完全可独立回滚。
