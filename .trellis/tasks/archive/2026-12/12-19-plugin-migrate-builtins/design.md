# 子任务 4 技术设计：CompressExcel 与 ConvertImage 迁出方案

## 1. 算法复用策略（零代码重复）

- `crates/core/src/excel_compress.rs` 与 `crates/core/src/image_convert.rs` 当前在 `arke-core` 中；因为 `arke-core` 依赖 Windows 特定模块（如 `winfs.rs`），不直接将整个 `arke-core` 编译到 `wasm32-wasip2`，而是把这两块纯字节/流式算法抽离为无平台依赖的纯 Rust 逻辑（或独立轻量库 crate / 插件内共享纯逻辑模块），确保在 `wasm32-wasip2` 目标下零 Win32 依赖顺利编译。
- 插件目录置于独立 workspace `plugins/compress-excel/` 与 `plugins/convert-image/`（避免根 workspace 默认 `cargo build` 强制要求安装 `wasm32-wasip2` target，开发时按需或经 `xtask` 编译）。

## 2. 两步安全切换

1. **阶段 A（并行验证）**：构建两个 `.xarke-plugin` 包，在集成测试中经本地 mock R2 安装运行，跑通全部等价用例并测得性能/内存基线。
2. **阶段 B（切流与清理）**：
   - 从 `crates/app/src/plugins.rs` 的 `PluginId` 中退休 `CompressExcel` / `ConvertImage`（仅保留 `VideoPreview`、`PdfPreview`），但保留 `Settings::plugins_disabled` 迁移读取与未知 key 透传。
   - 新增 `Settings::plugin_migration_dismissed: bool`（默认 `false`）用于记录用户是否已完成或关闭迁移提示横幅。
   - 移除 `crates/app/src/compress_excel.rs` 与 `explorer_menu.rs` 中写死的对应内置命令，并将原测试改造/迁移为基于官方插件包的集成测试。

## 3. 内存与性能边界

- 大图转换与含大量高清图片的 `.xlsx` 压缩需要较高临时像素缓冲，两款插件在 `plugin.toml` 中声明 `high_memory`（上限 512 MiB），并在 `convert-image` 批量处理时逐张流式处理、每张释放解码缓冲区，防止多选百张图叠加 OOM。
