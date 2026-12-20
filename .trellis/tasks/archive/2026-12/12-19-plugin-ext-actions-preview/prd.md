# 子任务 3：扩展点 A — 右键文件动作、声明式参数表单与文件预览提供者

> 所属总任务：`.trellis/tasks/12-19-cloud-plugin-loading/`
> 前置依赖：`12-19-plugin-core-runtime`、`12-19-plugin-r2-registry`

## 目标

打通文件管理器最高频的两类插件扩展面：右键菜单文件动作（含子菜单、声明式参数表单弹窗、OpCenter 进度/取消、Toast 与剪贴板桥接）和文件预览/Quick Look 提供者（结构化安全渲染输出）。

## 需求

- **右键菜单动作扩展（`explorer_menu.rs`、`menu_order.rs`）**：
  - 建菜单时仅按内存中的 `plugin.toml` 规则做同步匹配（扩展名白名单、文件/目录/混合类型、单选/多选/最小最大选中数），零 WASM 调用延迟。
  - 支持一级菜单项与分组子菜单（如多目标格式转换）。
  - 兼容用户现有的右键隐藏规则（`Settings::menu_hidden`），且插件被禁用或卸载时菜单立即消失、已打开弹窗提交前二次校验启用态。
- **声明式参数表单弹窗（`plugin_dialogs.rs`）**：
  - 支持动作声明 `form` 字段：单选档位（Radio/Choice）、下拉框（Select）、数字/滑块（Number/Range）、开关（Checkbox）、文本输入（Text）、路径/文件名模板，带默认值、说明文案与前端范围校验。
  - 弹窗遵循 `.trellis/spec/arke-app/backend/modal-dialogs.md` 规范，原生 GPUI 渲染。
- **宿主执行与安全文件写回桥接**：
  - 动作执行在后台线程运行，自动注册到 `OpCenter` 显示任务名称、进度百分比与取消按钮（点击取消立即触发 WASM epoch 中断）。
  - 提供宿主受控能力：Toast 通知、剪贴板读写（需 `clipboard` 权限）、同目录新建输出文件（自动避重名，需 `fs_create_sibling`）与原子替换+可选 `.bak` 备份（需 `fs_write_selected`）。
  - 执行完成后自动触发目标目录局部刷新与选中高亮。
- **文件预览与 Quick Look 提供者（`explorer_preview.rs`）**：
  - 按扩展名路由至已启用插件的 `previewers`，沿用 80ms 防抖、generation 去重与后台取消机制。
  - 支持结构化安全输出类型：`PlainText`、`Code { language }`（走既有高亮）、`Markdown`（走既有 Markdown 渲染）、`Table { headers, rows }`、`Svg`（走既有 `resvg`）、`PngBytes` / `RgbaImage`、`KeyValues`、`Unsupported`。
  - 插件未命中、超时（默认 2s）或报错时，记录日志并自动回退至 Arke 默认预览，绝不卡死或白屏。

## 验收标准

- [ ] 启用测试动作插件后，选中匹配文件右键可见插件项及子菜单；选中不匹配文件或禁用插件时不可见。
- [ ] 带声明式表单的动作可正常弹出模态框、校验必填/范围、把表单值传入 WASM，并在 OpCenter 显示进度与支持取消中断。
- [ ] 宿主原子写回与 `.bak` 备份在插件中途失败/取消时保持源文件完整无损。
- [ ] 启用测试预览插件后，侧边预览栏与 Quick Look 均能正确渲染文本/Markdown/表格/SVG/PNG 输出；快速上下键切文件时旧任务被取消不串图；插件超时/Trap 自动回退默认大图标视图。
- [ ] GPUI 集成测试覆盖菜单注入、表单提交、取消中断与预览回退。

## Out of Scope

- 将现有 `CompressExcel` / `ConvertImage` 迁移出去（归属子任务 #4 `plugin-migrate-builtins`）。
- 自定义列、全局搜索、侧边面板与钩子（归属子任务 #5–#8）。
