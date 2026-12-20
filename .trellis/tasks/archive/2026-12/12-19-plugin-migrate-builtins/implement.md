# 子任务 4 执行计划：`12-19-plugin-migrate-builtins`

## 前置依赖

- 必须先完成 `12-19-plugin-core-runtime`、`12-19-plugin-r2-registry` 与 `12-19-plugin-ext-actions-preview`。

## 有序实现清单

1. 检查并整理 `excel_compress` 与 `image_convert` 的纯算法边界（剥离文件系统直连，改为字节流/临时流输入输出，以便 WASM 复用）。
2. 建立 `plugins/` 独立插件构建区，实现 `plugins/compress-excel`（`plugin.toml` + 声明式参数表单 + `wasm32-wasip2` 组件）与 `plugins/convert-image`（多格式子菜单 + 流式批量转换）。
3. 编写等价测试套件与性能/内存基线测试，验证 `wasm32-wasip2` 组件通过 mock R2 安装、运行、取消、错误处理全流程。
4. 在 `crates/app` 实现老用户迁移提示与 `plugins_disabled` 兼容读取（同时覆盖 `parse_settings` 与 `parse_export`）。
5. 切流并清理 `crates/app` 中原硬编码的 `CompressExcel` / `ConvertImage` 逻辑，确认 `VideoPreview` / `PdfPreview` 与 VLC/PDFium 能力包全部测试通过。
6. 执行 `cargo xtask plugin-pack` / `plugin-publish --dry-run` 验证 R2 产物结构与签名。

## 验证命令

- `cargo xtask plugin-validate plugins/compress-excel && cargo xtask plugin-validate plugins/convert-image`
- `cargo test --workspace`
- `cargo clippy --workspace --all-targets -- -D warnings`

## 回滚点

- 阶段 A 未删除任何内置代码；仅在阶段 A 全量等价测试与内存/性能基线通过后才执行阶段 B 清理。
