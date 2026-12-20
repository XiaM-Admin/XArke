# 子任务 2 执行计划：`12-19-plugin-r2-registry`

## 前置依赖

- 必须先完成 `12-19-plugin-core-runtime`（提供 `crates/plugins` 清单校验与运行时加载接口）。

## 有序实现清单

1. 在 `crates/plugins` 实现 `registry.rs`（`RegistryIndex` 结构、三层源模型、`minisign` 验签、`HttpClient` trait、离线缓存回退）。
2. 在 `crates/plugins` 实现 `store.rs`（安全 ZIP 解压防 Zip Slip/炸弹、事务性安装/更新/回滚/卸载、并发下载锁与进度快照、`state.json` 持久化）。
3. 在 `crates/app/src/settings.rs` 扩展 `plugin_sources` / `plugin_dev_mode` 字段（遵循 `settings-json.md`，双路径测试）。
4. 在 `crates/app/src/plugins.rs` 接入 `PluginService` 全局服务与 `win_http` 适配器。
5. 新增 `crates/app/src/plugin_dialogs.rs`（权限确认弹窗、自定义源管理弹窗）并升级 `crates/app/src/workspace_plugins.rs`（内置/已安装/市场分区 UI + 多语言文案）。
6. 在 `tools/xtask/src/plugins.rs` 实现 `plugin-validate` / `plugin-pack` / `plugin-sign` / `plugin-publish` 子命令并接入 `tools/xtask/src/main.rs`。
7. 编写验签/安全解压/事务安装/更新回滚单元测试、mock HTTP 集成测试与 GPUI 设置页测试。

## 验证命令

- `cargo test -p arke-plugins -p xtask`
- `cargo test -p arke-app plugins`
- `cargo test -p arke-app ui_text_comes_from_locales`
- `cargo clippy --workspace --all-targets -- -D warnings`

## 回滚点

- 改动局限于 `crates/plugins`、`tools/xtask` 及 `crates/app` 的插件设置页，不影响文件浏览与既有内置插件功能。
