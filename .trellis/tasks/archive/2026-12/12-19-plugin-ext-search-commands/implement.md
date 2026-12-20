# 子任务 6 执行计划：`12-19-plugin-ext-search-commands`

## 前置依赖

- 必须先完成 `12-19-plugin-core-runtime`。

## 有序实现清单

1. 在 `crates/plugins` 实现 `search` / `command` / `filter` / `extract-text` 宿主调用封装与限时/取消控制。
2. 在 `crates/app/src/global_search.rs` 接入插件搜索提供者聚合、前缀路由、过期丢弃与动作回传。
3. 在 `crates/app/src/commands.rs` 与快捷键设置页接入动态插件命令、`RunPluginCommand` Action 调度及 `Settings::shortcuts` 持久化。
4. 在 `crates/app/src/explorer_filters.rs` 及内容搜索桥接处接入插件自定义过滤器与只读文本抽取器。
5. 编写单元测试与 GPUI 交互测试（搜索前缀/防抖取消、命令面板执行与改键、过滤与超时降级）。

## 验证命令

- `cargo test -p arke-plugins`
- `cargo test -p arke-app search`
- `cargo test -p arke-app key`
- `cargo clippy --workspace --all-targets -- -D warnings`

## 回滚点

- 静态内置 `COMMANDS` 与既有 Everything/内置搜索路径保持原样，插件路由为纯增量扩展。
