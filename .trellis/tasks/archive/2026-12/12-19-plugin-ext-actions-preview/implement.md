# 子任务 3 执行计划：`12-19-plugin-ext-actions-preview`

## 前置依赖

- 必须先完成 `12-19-plugin-core-runtime` 与 `12-19-plugin-r2-registry`。

## 有序实现清单

1. 在 `crates/plugins` 完善 `actions` 与 `preview` 宿主调用封装、`FormSchema`/`FormValue` 校验、以及宿主侧原子文件写入/新建输出文件桥接。
2. 在 `crates/app/src/plugin_dialogs.rs` 新增通用声明式模态表单弹窗 `PluginFormDialog`（支持所有表单控件类型、键盘确认/Esc 取消、错误校验提示）。
3. 在 `crates/app/src/explorer_menu.rs` 与 `workspace.rs` 接入插件右键菜单项/子菜单、OpCenter 进度/取消与 Toast 反馈。
4. 在 `crates/app/src/explorer_preview.rs` 接入插件预览提供者路由（侧边栏 + Quick Look）、安全渲染体映射、防抖取消与超时/异常回退。
5. 使用测试 `.wasm` 动作插件与预览插件编写端到端单元测试与 GPUI 交互测试。

## 验证命令

- `cargo test -p arke-plugins`
- `cargo test -p arke-app plugins`
- `cargo test -p arke-app preview`
- `cargo clippy --workspace --all-targets -- -D warnings`

## 回滚点

- 菜单与预览均在原有逻辑旁增设插件分支，未改动任何原生预览或内置菜单命令，随时可关闭开关回退。
