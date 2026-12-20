# 子任务 7 执行计划：`12-19-plugin-ext-sidebar-ui`

## 前置依赖

- 必须先完成 `12-19-plugin-core-runtime`。

## 有序实现清单

1. 在 `crates/plugins` 实现 `ui` 宿主调用、节点总数/深度/循环引用安全校验器与意图分发类型。
2. 新建 `crates/app/src/plugin_ui.rs`，实现受控声明式组件集到原生 GPUI 元素的渲染器，以及输入框/滚动条本地状态保持。
3. 在 `crates/app/src/workspace_sidebar.rs`、`workspace_rail.rs` 与 `workspace.rs` 接入插件面板入口、右侧/侧边停靠槽位、`Splitter` 宽度与展开态持久化。
4. 接入当前目录/选中项节流同步、惰性实例化及面板异常恢复卡片。
5. 编写节点校验单元测试（超限/深嵌套/环检测）与 GPUI 交互测试（展开面板、点击事件回传更新 UI、跳转目录、故障恢复）。

## 验证命令

- `cargo test -p arke-plugins`
- `cargo test -p arke-app plugin_ui`
- `cargo test -p arke-app sidebar`
- `cargo clippy --workspace --all-targets -- -D warnings`

## 回滚点

- 无已安装面板插件时，侧边栏与折叠图标栏 UI 与现有布局完全一致，零视觉变动。
