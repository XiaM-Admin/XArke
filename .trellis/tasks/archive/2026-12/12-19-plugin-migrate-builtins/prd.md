# 子任务 4：将 CompressExcel 与 ConvertImage 迁出为首批官方云端 WASM 插件

> 所属总任务：`.trellis/tasks/12-19-cloud-plugin-loading/`
> 前置依赖：`12-19-plugin-core-runtime`、`12-19-plugin-r2-registry`、`12-19-plugin-ext-actions-preview`

## 目标

将两个纯 Rust 内置功能——「压缩 Excel（`compress_excel`）」和「转换图片（`convert_image`）」——迁出为首批官方 Cloudflare R2 云端 WASM 插件，端到端验证“第三方开发 → 打包签名 → R2 上架 → 客户端安装 → 真实业务执行”全链路；同时保持依赖原生 DLL 的 `VideoPreview`、`PdfPreview` 与 VLC/PDFium 引擎能力包完全不动。

## 需求

- **官方云端插件 1：`official.compress-excel`**
  - 复用 `crates/core/src/excel_compress.rs` 核心逻辑编译为 `wasm32-wasip2` 组件（避免复制维护两份算法）。
  - 声明右键单选 `.xlsx` 动作与声明式参数表单（质量档位：轻量/平衡/极致 + 自定义 JPEG 质量 + PNG 转 JPEG + 是否保留 `.bak` 备份），完整复刻原 `CompressExcelDialog` 核心交互。
  - 通过宿主原子替换 + OpCenter 进度 + Toast 展示压缩前后体积对比；若压缩后未变小则不替换原文件。
- **官方云端插件 2：`official.convert-image`**
  - 复用 `crates/core/src/image_convert.rs` 核心逻辑编译为 `wasm32-wasip2` 组件。
  - 声明右键子菜单「转换图片 › PNG / JPEG / WebP / BMP / ICO / TIFF」等目标格式，支持单选与多选批量转换，输出至源文件同目录自动避重名，并接入 OpCenter 批量进度与取消。
- **零断档升级兼容与迁移体验**：
  - `VideoPreview` 与 `PdfPreview` 仍留在 `crates/app/src/plugins.rs` 的内置开关与「设置 › 插件 › 内置功能」分区。
  - 遵循 `.trellis/spec/arke-app/backend/settings-json.md`：老用户 `settings.json` 或备份里的 `plugins_disabled` 继续保留未知 key 透传；升级后检测到老用户未禁用旧版 `compress_excel` / `convert_image` 且尚未安装对应云端插件时，在「设置 › 插件」顶部展示非侵入式一键迁移提示条（“原内置功能已升级为官方云端插件，一键安装”），离线时引导离线导入 `.xarke-plugin`。
  - 两款官方插件在测试与 R2 打包验证全部通过后，清理 `crates/app` 中硬编码的 `compress_excel.rs` 弹窗及 `explorer_menu.rs` 对应内置分支，并更新相关 spec。
- **发布打包演练**：使用 `cargo xtask plugin-pack` / `plugin-sign` / `plugin-publish --dry-run` 生成合规包、签名与 `registry.json` 条目。

## 验收标准

- [ ] `official.compress-excel` 与 `official.convert-image` 均成功编译为 `wasm32-wasip2` 组件并通过 `cargo xtask plugin-validate` 与 `plugin-pack`。
- [ ] 端到端行为等价测试覆盖原 `tests_compress_excel.rs`（体积缩小替换+`.bak`、未变小不替换、非 zip 报错、取消中断）与 `tests_convert_image.rs`（多格式转换、多选批量、同目录避重名）核心用例。
- [ ] 老用户升级兼容测试覆盖：`plugins_disabled` 为空触发迁移提示、含 `compress_excel` 时不重复推荐、备份导入/导出不丢失未知 key。
- [ ] `VideoPreview`、`PdfPreview` 与 VLC/PDFium 能力包全部既有测试零回归。
- [ ] 性能基准记录：对比原生与 WASM 执行典型图片（4K PNG→WebP/JPEG）与典型带图 `.xlsx` 压缩耗时与内存峰值，确保在 `high_memory`（512 MiB）限额内稳定完成。

## Out of Scope

- 迁移 `VideoPreview`（VLC）与 `PdfPreview`（PDFium）——两者依赖原生 Windows DLL 与硬件渲染，永久保留为原生内置+引擎能力包。
