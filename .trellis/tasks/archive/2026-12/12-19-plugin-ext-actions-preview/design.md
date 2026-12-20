# 子任务 3 技术设计：右键文件动作、声明式参数表单与预览提供者

## 1. 菜单匹配与调度流

```text
右键触发 (explorer_menu.rs)
  → PluginService::matching_actions(&selection)  [纯内存 O(N) 匹配 manifest，不调 WASM]
  → 注入菜单项 / 子菜单（受 menu_hidden 与启用态门控）
  → 用户点击动作
      ├── 动作含 form schema → Workspace 打开 PluginFormDialog（模态）→ 提交后派发
      └── 无表单 → 直接派发
  → OpCenter::begin(job_id) + 后台线程调用 PluginRuntime::run_action(ctx, cancel_token)
  → 宿主回调（progress / notify / atomic_write / create_sibling）经 channel 回到 UI
  → OpCenter::finish + Toast + 目录刷新
```

## 2. 声明式表单与安全文件写入

- 表单字段 schema 定义在 `crates/plugins/src/manifest.rs` 与 `wit/v1/types.wit` 保持同构，值以强类型 `FormValue`（`Bool | Int | Float | Text | Choice`）序列化回传。
- 原子文件替换由宿主实现（`host::commit_atomic_replace(target, temp_data, make_backup)`）：
  - 校验 `target` 位于本次调用授权的选中文件列表内；
  - 写入同目录临时文件 + `sync_all`；
  - 可选先将原文件重命名为不覆盖已有文件的 `.bak`（复用 `excel_compress.rs` 同款命名策略）；
  - 原子替换目标路径，避免 WASM 直接操作宿主目录 rename 带来的竞态或越权。

## 3. 预览管道集成

- `explorer_preview.rs` 中新增 `PreviewBody::Plugin(PluginPreviewBody)` 或直接映射到既有渲染变体（优先复用现有 `TextDoc` / `Markdown` / `WorkbookView`-like Table / `RenderImage` / `KeyValues`，最大限度减少 UI 重复实现）。
- 优先级策略：原生核心预览（图片/文本/PDF/视频等）与插件预览允许在清单中声明 `priority`（`fallback` 默认不抢占原生；`override` 允许用户在插件设置里显式覆盖某后缀）。
- 取消机制：绑定 `PreviewSession` 现有的取消标志到 Wasmtime epoch deadline，切换焦点即终止正在运行的预览 WASM。
