# 子任务 7：扩展点 D — 独立侧边面板与安全声明式 UI 组件树协议

> 所属总任务：`.trellis/tasks/12-19-cloud-plugin-loading/`
> 前置依赖：`12-19-plugin-core-runtime`

## 目标

允许第三方 WASM 插件向 Arke 注册独立侧边/右侧可停靠面板，并通过一套版本化、有限且安全的声明式 UI 组件树协议，由 GPUI 按当前系统主题统一原生渲染，彻底避免暴露不稳定的 GPUI 内部 ABI。

## 需求

- **侧边栏与折叠图标栏扩展入口（`workspace_sidebar.rs`、`workspace_rail.rs`、`workspace.rs`）**：
  - 插件可在 `plugin.toml` 中声明侧边面板：`id`、`title`、SVG 图标（清洗后）、默认停靠位置（左侧导航拓展区 / 右侧辅助面板区）。
  - 面板在折叠侧边图标栏（`workspace_rail.rs`）与完整侧边栏中均有一键切换入口，记忆用户上次展开状态与分隔条宽度（可复用 `Splitter`）。
  - 惰性激活：仅当面板实际打开可见时才触发插件 UI 渲染与事件推送，关闭面板后停止推送、不耗资源。
- **版本化安全声明式 UI 协议（WIT `arke:plugin/ui` + `crates/app/src/plugin_ui.rs`）**：
  - 宿主原生渲染受控组件集合：
    - 布局与信息：`Column`、`Row`、`Section`、`Divider`、`Spacer`、`Text`（语义字号/色调）、`Icon`、`Badge`、`KeyValue`、`Progress`、`EmptyState`、`CodeBlock`
    - 交互控件：`Button`、`TextInput`、`Toggle`、`Select`、`List`（虚拟滚动支持长列表）、`Tree`
  - 严格限制单次 UI 树节点上限（如 2,000 节点）与最大嵌套深度（如 16 层），防恶意插件用超大 UI 树拖死渲染线程。
  - 事件回传模型：用户点击、输入（带防抖）、勾选、切换列表项时，宿主把 `UiEvent { widget_id, kind, payload }` 异步发给插件；插件返回更新后的 UI 树以及可选宿主意图（如 `NavigateTo(path)`、`SelectFiles(paths)`、`Notify(msg)`、`CopyText(text)`）。
- **上下文同步与故障隔离**：
  - 当前目录或选中文件变更时（节流 100ms），向当前打开的面板推送只读上下文摘要，驱动面板自动刷新。
  - 面板渲染超时或 Trap 时，仅在该面板内展示错误卡片与「重新加载」按钮，不波及主文件浏览器与其他面板。

## 验收标准

- [ ] 启用测试面板插件后，可在侧边栏/图标栏看到插件入口并点击展开，调整面板宽度且跨重启记忆。
- [ ] 声明式 UI 渲染器支持全部声明组件、自动适配明暗主题，且节点超限/深度超限时优雅截断报错而非卡顿或崩溃。
- [ ] 交互闭环验证：面板内按钮点击、文本输入、列表项点击能回传 WASM 并更新 UI 树；面板返回的 `NavigateTo` 意图能安全跳转当前标签页目录。
- [ ] 面板未打开时不触发插件渲染调用；打开后切换目录能收到节流上下文刷新；插件 Trap 后展示恢复卡片且主界面保持流畅。

## Out of Scope

- 暴露原始 GPUI `Render` / `Window` / GPU Shader / WebView 嵌入。
- 事件钩子、主题/图标包与公开第三方 SDK 文档（归属子任务 #8）。
