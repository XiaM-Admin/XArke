# 子任务 8 技术设计：事件钩子、主题/图标包与第三方开发者 SDK

## 1. 异步事件总线（Fire-and-Forget）

- `PluginService` 内置有界事件通道（容量 256，使用 `flume`），后台专用分发器按订阅列表投递，高频 `on_selection_changed` / `on_dir_changed` 做 100ms 尾节流合并。
- 每个钩子调用超时预算 1s，永不把钩子失败反馈为文件操作失败。

## 2. 纯数据型主题与图标包加载

- `manifest.rs` 允许 `kind = "theme"` 或 `"icon-pack"` 时省略 `plugin.wasm`（零 WASM 实例开销）。
- 主题文件 `assets/theme.json` 反序列化为现有 `ThemePalette` 补丁结构体（缺失字段继承浅色/深色基线主题），并校验前景/背景对比度下限防止不可读白字白底。
- 图标包在安装/加载时解析扩展名 → SVG 字节表，校验 SVG 不含 `<script>`、`<foreignObject>`、外部 `href`（防 SSRF/XSS），解析失败条目记录告警并忽略。

## 3. `arke-plugin-sdk` 设计

- 独立 crate `crates/plugin-sdk`（面向 `wasm32-wasip2` guest，不拉入 `wasmtime` 宿主依赖），内嵌 `wit/v1/` 副本（由测试断言与 `crates/plugins/wit/v1/` 字节一致，防契约漂移）。
- 提供 ergonomically 宏（如 `arke_plugin_sdk::export_plugin!(MyPlugin);`）与流式 Builder（`PreviewBuilder`、`UiTreeBuilder`、`FormBuilder`），大幅降低第三方开发者样板代码量。
