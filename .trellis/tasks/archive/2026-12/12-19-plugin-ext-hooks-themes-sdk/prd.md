# 子任务 8：扩展点 E — 文件事件钩子、主题/图标包与第三方开发者 SDK

> 所属总任务：`.trellis/tasks/12-19-cloud-plugin-loading/`
> 前置依赖：`12-19-plugin-core-runtime`、`12-19-plugin-r2-registry`、`12-19-plugin-ext-actions-preview`、`12-19-plugin-ext-columns-metadata`、`12-19-plugin-ext-search-commands`、`12-19-plugin-ext-sidebar-ui`

## 目标

补齐完整第三方插件生态的最后一环：异步只读文件与导航生命周期事件钩子、纯数据型主题与文件图标包扩展，以及面向外部社区开发者的公开 Rust SDK（`arke-plugin-sdk`）、WIT 契约发布包、多场景官方示例模板与开发者文档。

## 需求

- **异步文件与导航事件钩子（`explorer_ops.rs`、`explorer.rs`、`hooks.wit`）**：
  - 支持订阅：`on_startup`、`on_dir_changed`、`on_selection_changed`、`on_files_created`、`on_files_renamed`、`on_files_deleted`、`on_files_copied`。
  - 严格**异步只读广播**（带合并节流与有界队列，队满丢弃最旧事件），严禁阻塞任何文件操作或 UI 导航主路径；必须显式声明 `hooks` 权限。
- **纯数据型主题与文件图标包（`theme.rs`、`assets.rs`）**：
  - 允许无 `plugin.wasm` 的纯数据插件包（仅 `plugin.toml` + `assets/theme.json` 和/或 `assets/icons/*.svg` + 映射表），通过同一 Cloudflare R2 市场与三层信任模型安装、启用与卸载。
  - 主题包校验必需语义色彩令牌与基本可读对比度，集成进「设置 › 外观」主题列表；卸载当前激活主题时自动安全回退至默认主题。
  - 文件图标包支持按扩展名/文件类型覆盖图标（SVG 经安全清洗并走既有 `resvg` 渲染），损坏或缺失的图标条目静默回退至 Arke 默认图标。
- **公开第三方开发者 SDK 与生态工具链（`crates/plugin-sdk/`、`plugins/examples/`、`docs/plugin-development.md`）**：
  - 提供面向社区开发者的 `arke-plugin-sdk` crate（封装 `wit-bindgen` 生成代码、导出宏、表单/UI 树/预览构建器、错误辅助类型）。
  - 同步导出独立版本化 WIT 包（供 Go / JS ComponentizeJS / Python componentize-py 等多语言开发者直接消费）。
  - 提供覆盖全部扩展面的官方示例插件模板（动作+表单、预览器、自定义列+徽章、搜索源+命令、侧边声明式 UI、事件钩子、纯数据主题/图标包）。
  - 编写完整中文/英文开发者指南（`docs/plugin-development.md`）：本地初始化 → 本地目录热重载调试 → 权限与安全最佳实践 → `cargo xtask plugin-validate` / `plugin-pack` 打包 → 提交官方 R2 仓库或自托管自定义 R2 源指南。
- **Spec 文档同步**：更新 `.trellis/spec/arke-app/backend/plugins.md` 并沉淀插件平台架构与契约 spec。

## 验收标准

- [ ] 启用测试钩子插件后，复制/重命名/删除与切目录均异步投递事件；慢速/阻塞钩子插件不影响主文件操作耗时且超限被熔断。
- [ ] 纯数据主题包与图标包无需 `.wasm` 即可通过 R2/本地安装并在外观与文件列表中实时生效，卸载后自动安全回退默认主题/图标。
- [ ] `crates/plugin-sdk` 与全部官方示例插件均可干净编译为 `wasm32-wasip2` 并通过 `cargo xtask plugin-validate`。
- [ ] 按 `docs/plugin-development.md` 步骤可在全新临时目录完成第三方插件从创建、本地热重载加载到打包校验的全流程。

## Out of Scope

- 在线社区插件审核门户网站（通过 GitHub PR + `xtask` 签名发布至 R2 即可完成生态上架）。
