# 子任务 1 执行计划：`12-19-plugin-core-runtime`

## 前置依赖

- 无。

## 有序实现清单

1. 在根 `Cargo.toml` 注册 `crates/plugins` 与裁剪后的 `wasmtime` / `wasmtime-wasi` / `toml` / `semver` 依赖，先跑 `cargo deny check` 确认许可证与来源合规。
2. 编写 `crates/plugins/wit/v1/*.wit` 契约文件并通过 `wasmtime::component::bindgen!` 验证宿主绑定生成。
3. 实现 `manifest.rs`：`plugin.toml` 数据结构、强校验规则（ID/semver/api_version/权限/贡献点/防路径穿越）及单元测试。
4. 实现 `sandbox.rs`：默认拒绝 `WasiCtx` 构造、私有目录挂载防逃逸、`ResourceLimiter`（内存与表限制）、`ScopedCap` 与域名白名单校验。
5. 实现 `runtime.rs`：共享 `PluginEngine`、epoch ticker、组件预编译缓存、调用级 `Store` 调度、取消令牌与熔断状态机。
6. 实现 `watcher.rs` 与本地目录加载器（扫描 `installed/` 与开发目录，监听变更热重载）。
7. 编写小型 Rust fixture 组件（正常、死循环、超内存、越权访问），编译为测试用 `wasm32-wasip2`（或内置预编译/构建脚本测试），完善全量单测与集成测试。

## 验证命令

- `cargo deny check`
- `cargo test -p arke-plugins`
- `cargo clippy -p arke-plugins --all-targets -- -D warnings`

## 回滚点

- 独立 crate，尚未接入 `crates/app`，回滚只需从 workspace 移除 `crates/plugins`。
