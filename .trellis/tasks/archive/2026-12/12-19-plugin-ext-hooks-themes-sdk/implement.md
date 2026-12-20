# 子任务 8 执行计划：`12-19-plugin-ext-hooks-themes-sdk`

## 前置依赖

- 必须先完成前 7 个子任务（`12-19-plugin-core-runtime` 至 `12-19-plugin-ext-sidebar-ui`），确保 WIT v1 全套扩展面稳定后再固化公开 SDK 与文档。

## 有序实现清单

1. 在 `crates/plugins` 实现有界异步事件分发器与纯数据主题/图标包加载校验器（含 SVG 安全清洗与对比度检查）。
2. 在 `crates/app` 的 `explorer_ops.rs` / `explorer.rs` 接入非阻塞钩子广播，在 `theme.rs` / `assets.rs` / 外观设置接入插件主题与图标包动态切换及卸载回退。
3. 构建 `crates/plugin-sdk`（WIT 一致性测试 + Guest 宏 + Builder 封装）。
4. 在 `plugins/examples/` 编写覆盖所有扩展点的最小示例模板插件并通过 `wasm32-wasip2` 编译与 `plugin-validate`。
5. 编写 `docs/plugin-development.md` 开发者指南并同步更新 `.trellis/spec/arke-app/backend/plugins.md` 及新增插件平台规范文档。
6. 运行全 workspace 测试、clippy、deny 与跨子任务端到端回归。

## 验证命令

- `cargo test --workspace`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo deny check`
- `cargo xtask plugin-validate` 遍历所有 `plugins/examples/*`

## 回滚点

- 钩子与主题/图标包均按安装态条件启用；无插件时零行为变更。
