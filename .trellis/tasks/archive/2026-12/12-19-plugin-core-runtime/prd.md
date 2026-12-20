# 子任务 1：WASM Component Model 核心宿主与安全沙箱

> 所属总任务：`.trellis/tasks/12-19-cloud-plugin-loading/`
> 前置依赖：无（全平台底层基础）

## 目标

构建独立的 workspace crate `crates/plugins`，实现基于 `wasmtime` + WASI Preview 2 + 版本化 WIT 契约的插件宿主引擎、清单校验器、默认拒绝权限沙箱、资源/超时隔离，以及本地目录加载与开发者热重载能力。

## 需求

- **独立 crate 隔离**：在根 `Cargo.toml` 新增 `crates/plugins`，裁剪 `wasmtime` / `wasmtime-wasi` 特性（禁用非必要 `wat`/调试器特性），满足 `deny.toml` 许可要求（`Apache-2.0 WITH LLVM-exception`）。
- **版本化 WIT 契约（`wit/v1/`）**：定义 `arke:plugin@1.0.0` 核心包与分层接口（`types`、`host`、`actions`、`preview`、`columns`、`search`、`ui`、`hooks`），通过 `wasmtime::component::bindgen!` 生成强类型宿主绑定。
- **插件清单（`plugin.toml`）解析与校验**：
  - 校验唯一 ID 格式（`^[a-z0-9][a-z0-9._-]{2,63}$`）、semver 版本、`api_version` 兼容性、必填元数据、入口文件（逻辑插件必填 `plugin.wasm`，纯数据主题/图标包可省略）及路径穿越防护。
  - 结构化权限声明：`fs_read_selected`、`fs_write_selected`、`fs_create_sibling`、`fs_read_dir`、`net_hosts`（精确 HTTPS 域名列表）、`clipboard`、`notify`、`storage`、`high_memory`。
  - 贡献点声明：`actions`、`previewers`、`columns`、`badges`、`search_providers`、`commands`、`panels`、`hooks`、`themes`。
- **默认拒绝能力沙箱**：
  - `WasiCtx` 默认无环境变量、无宿主机目录、无裸 socket；仅挂载规范化校验后的私有数据目录 `%LOCALAPPDATA%\Xarke\plugins\data\<id>\`。
  - 文件读写与网络访问全部经宿主受控能力桥接（`host` interface），拒绝未授权路径/域名与符号链接逃逸。
- **防卡死与防 OOM 隔离**：
  - 共享 `Engine` 启用 `epoch_interruption(true)`（50ms 心跳线程），支持按调用类型设置超时预算和外部取消令牌（`AtomicBool`）。
  - `ResourceLimiter` 限制单实例线性内存上限（默认 128 MiB，声明 `high_memory` 后最高 512 MiB）与表上限。
  - Trap/超时/OOM 仅返回类型化错误 `PluginError`，连续故障达阈值后自动标记插件为 `Faulted` 并支持手动重载。
- **本地加载与开发热重载**：支持扫描本地已安装目录与开发者目录，监听 `plugin.toml` / `plugin.wasm` 变更并重新编译缓存组件。

## 验收标准

- [ ] `crates/plugins` 编译通过，`cargo deny check` 与 `cargo clippy --workspace --all-targets -- -D warnings` 零告警。
- [ ] `plugin.toml` 校验覆盖合法清单、非法 ID、路径穿越（`../`）、不兼容 `api_version` 与未知权限拒收测试。
- [ ] 至少 3 个真实编译的测试 `.wasm` 组件 fixture 跑通集成测试：
  - 正常组件：执行初始化、调用宿主日志/私有存储并返回结构化结果。
  - 死循环组件：在超时预算内被 epoch 中断返回 `PluginError::Timeout`，宿主线程正常回收。
  - 越权/OOM 组件：申请超额内存或访问未授权路径/域名被沙箱拒绝，不触发进程崩溃。
- [ ] 本地开发目录修改 `plugin.wasm` 后触发热重载，新版本组件立即生效。

## Out of Scope

- Cloudflare R2 网络拉取、签名校验与「设置 › 插件」UI（归属子任务 #2 `plugin-r2-registry`）。
- 将各扩展点接入 `crates/app` UI（归属子任务 #3–#8）。
