# 子任务 7 技术设计：独立侧边面板与安全声明式 UI 协议

## 1. ASCII UI 布局示意

```text
+------+--------------------+--------------------------------+------------------+
| Rail | 侧边栏             | 文件列表 (Explorer)            | 插件侧边面板     |
| [🏠] | 收藏 / 此电脑      | Name         Size     Modified | [🔧 Git 面板] [×]|
| [⭐] |  C:\               |  src/        —        12:01    |------------------|
| [🗑] |  D:\               |  Cargo.toml  4 KB     11:58    | 分支: main       |
| ---- | ------------------ |  README.md   6 KB     10:20    | [ 筛选变更...  ] |
| [🔧] | 标签页             |                                | • M Cargo.toml   |
| [📊] |                    |                                | • ? notes.md     |
|      |                    |                                | [刷新]  [复制]   |
+------+--------------------+--------------------------------+------------------+
```

## 2. 声明式 UI 数据模型与渲染管道

- `UiNode` 枚举在 `wit/v1/ui.wit` 中定义为扁平化节点表或受限递归树（推荐**节点表 `Vec<UiElement>` + 索引引用**，避免 WIT 深递归限制且天然支持 O(1) 节点总数与深度校验）。
- `crates/app/src/plugin_ui.rs` 负责把 `UiTree` 映射为原生 GPUI 元素：
  - 所有颜色、字号、圆角、间距全部走 `crate::theme` 语义令牌（无任意 CSS/RGB 越界），天然适配浅色/深色/Mica/对比度主题。
  - `TextInput` / `List` 滚动状态由宿主按 `(plugin_id, panel_id, widget_id)` 持久保存，避免插件每次返回新树时丢失光标位置或滚动条位置。
  - `NavigateTo` 等宿主意图均经过路径合法性校验（不允许静默执行外部 exe）。

## 3. 生命周期与防抖

- 面板会话状态 `PluginPanelSession { plugin_id, panel_id, tree: Option<UiTree>, loading: bool, error: Option<String>, rev: u64, cancel: Arc<AtomicBool> }`。
- 目录/选区变更经过 100ms 节流推送；单次 `render-panel` / `handle-event` 限时 2s，超限自动中断并展示错误恢复视图。
