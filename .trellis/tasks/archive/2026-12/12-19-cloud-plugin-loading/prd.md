# Arke 云端第三方插件平台（总任务）

## 目标与用户价值

为 Arke 建立面向第三方开发者的云端插件加载、安装与全能力扩展体系：基于现有 Cloudflare R2 静态存储分发插件索引与压缩包，基于 WebAssembly Component Model（`wasmtime` + WASI Preview 2 + 版本化 WIT）在安全沙箱中运行第三方插件，无需发版主程序即可动态安装、更新、启用、禁用与卸载扩展能力。

同时，将现有纯 Rust 实现的内置功能（`compress_excel`、`convert_image`）平滑迁出为首批官方云端 WASM 插件，验证完整生产闭环；保留依赖原生 DLL/Win32 的 `video_preview`、`pdf_preview` 及 VLC/PDFium 引擎能力包不变。

## 背景与仓库现状

- **现有内置插件系统**（`crates/app/src/plugins.rs:11-91`、`crates/app/src/workspace_plugins.rs:12-29`）：仅包含 4 个硬编码功能开关（`VideoPreview`、`PdfPreview`、`CompressExcel`、`ConvertImage`），记录于 `Settings::plugins_disabled`。
- **现有能力包分发**（`crates/app/src/packs.rs:1-450`、`.trellis/spec/arke-app/backend/capability-packs.md`）：仅服务 `Vlc` / `Pdfium` 两个原生 DLL 运行时，清单编译期嵌入。
- **可复用底座**：
  - Cloudflare R2 桶 `xarke` 与公开域名 `https://xarke.180402.xyz`（`tools/xtask/src/main.rs:211,1413,1550`），发布走 `cf r2 objects put`。
  - 客户端已有 `win_http`（含断点续传 `get_resumed_via`、代理支持）、`zip`、`sha2` 与 `minisign-verify` 公钥验签（`crates/app/src/update_sig.rs:18`）。
- **可迁出与需保留边界**：
  - 纯 Rust 可迁出：`crates/core/src/excel_compress.rs` + `crates/app/src/compress_excel.rs`、`crates/core/src/image_convert.rs`（无 Win32 强绑定）。
  - 保留原生：`video_host.rs`（VLC + D3D11/Media Foundation）、`pdf_session.rs`（PDFium + Win32）。
- **合规与平台约束**（`Cargo.toml`、`deny.toml`）：目标为 Windows x64 / arm64，`gpui-pre =0.3.11` 无跨 DLL UI ABI；`deny.toml` 已允许 `Apache-2.0 WITH LLVM-exception`（`wasmtime` 协议合规），严禁 GPL 依赖。

## 关键产品与架构决策

1. **开放定位**：直接面向第三方开发者开放，同时承载官方云端插件。
2. **主流运行时技术栈**：WebAssembly Component Model（`wasmtime` + WASI Preview 2 + 版本化 WIT 契约），独立收敛在 workspace crate `crates/plugins` 中，一份 `wasm32-wasip2` 组件通吃 Windows x64 / arm64。
   - 调研参考：[Zed Developing Extensions](https://zed.dev/docs/extensions/developing-extensions)、[Life of a Zed Extension](https://zed.dev/blog/zed-decoded-extensions)、[WASI Component Model vs Subprocess](https://www.buildmvpfast.com/blog/webassembly-server-plugins-wasi-component-model-2026)。
3. **三层信任与分发模型**（默认仅开启官方源）：
   - **官方 R2 签名源**：强制使用内置 `minisign` 公钥校验索引与插件包，安装及权限升级时弹出权限确认。
   - **本地侧载（开发者模式 / 离线包）**：支持本地目录热重载与 `.xarke-plugin` zip 安装，UI 显式标记“未签名本地插件”，仍受 WASM 权限沙箱约束。
   - **自定义第三方源 URL**：高级设置中可增删私有 R2 / HTTPS 静态索引源（可选绑定自定义 `minisign` 公钥）。
4. **存量内置功能边界**：
   - `compress_excel` 与 `convert_image` 迁出为首批官方 R2 云端 WASM 插件，采用零断档升级过渡（继承老用户 `Settings::plugins_disabled` 偏好，未禁用时提供一键迁移/自动引导）。
   - `video_preview`、`pdf_preview` 及 VLC/PDFium 引擎能力包保持原生内置，与云端插件在「设置 › 插件」页分区共存。

## 需求总览

- **R1 核心运行时与权限沙箱**：独立 `crates/plugins` 宿主引擎、版本化 WIT v1 契约、`plugin.toml` 清单校验、默认拒绝能力沙箱（显式授予选中文件/目录/网络域名/私有存储）、`epoch` 超时与内存限额、插件故障隔离与开发热重载。
- **R2 R2 云端市场与三层分发**：R2 静态索引与包布局、`minisign` 验签与 SHA-256 校验、断点续传下载、事务性安装/更新/卸载/版本回滚、三层源管理、「设置 › 插件」市场与权限管理 UI、`cargo xtask plugin-{validate,pack,sign,publish}` 发布链。
- **R3 右键动作、声明式表单与预览扩展**：右键菜单动态注入与子菜单、声明式参数弹窗、OpCenter 进度/取消/Toast/剪贴板、侧边预览与 Quick Look 结构化安全渲染提供者（文本/代码/Markdown/表格/SVG/PNG/键值卡片）。
- **R4 内置功能迁移**：将 `compress_excel` 与 `convert_image` 迁出为官方 R2 云端 WASM 插件，等价覆盖原核心行为并保持 `settings.json` 与备份导入兼容。
- **R5 自定义列、徽章与属性元数据**：详情视图插件列（排序/宽度/顺序持久化、异步批量缓存求值）、文件状态徽章、属性卡片自定义元数据分区。
- **R6 全局搜索源、目录过滤与命令面板**：全局搜索插件提供者、目录自定义筛选器/只读内容文本抽取、命令面板（Ctrl+Shift+P）插件命令注入与快捷键自定义。
- **R7 独立侧边面板与声明式 UI**：侧边栏/折叠图标栏插件面板入口、版本化安全声明式 UI 树协议（GPUI 原生渲染、事件回传、崩溃降级恢复）。
- **R8 事件钩子、主题/图标包与开发者 SDK**：异步只读文件与导航事件钩子、纯数据型主题/图标包插件、公开 `arke-plugin-sdk` + WIT 包 + 示例模板 + 开发者文档。

## 子任务拆解地图

> 注：父/子关系仅用于归类管理，严格依赖顺序写在各子任务的 `prd.md` 与 `implement.md` 中。

| 序号 | 子任务目录 | 范围 | 依赖 |
| --- | --- | --- | --- |
| 1 | `12-19-plugin-core-runtime` | `crates/plugins` 宿主引擎、WIT v1、沙箱与本地加载 | 无 |
| 2 | `12-19-plugin-r2-registry` | R2 签名市场、三层源、安装更新回滚、设置页 UI、`xtask` 发布 | #1 |
| 3 | `12-19-plugin-ext-actions-preview` | 右键动作、声明式表单对话框、OpCenter/Toast、预览与 Quick Look | #1, #2 |
| 4 | `12-19-plugin-migrate-builtins` | `compress_excel` + `convert_image` 迁出为官方云端 WASM 插件 | #1, #2, #3 |
| 5 | `12-19-plugin-ext-columns-metadata` | 详情视图自定义列、文件状态徽章、属性卡片元数据 | #1 |
| 6 | `12-19-plugin-ext-search-commands` | 全局搜索源、自定义过滤/文本抽取、命令面板命令与快捷键 | #1 |
| 7 | `12-19-plugin-ext-sidebar-ui` | 独立侧边面板与安全声明式 UI 协议 | #1 |
| 8 | `12-19-plugin-ext-hooks-themes-sdk` | 文件事件钩子、纯数据主题/图标包、公开 SDK 与示例文档 | #1–#7 |

## 跨子任务验收标准

- [x] 所有 8 个子任务均独立通过 `cargo test`、`cargo clippy`、`cargo deny check` 及 UI/集成测试。
- [x] 不升级 `arke.exe` 即可从 R2 市场发现、验签、安装、更新、禁用与卸载第三方 WASM 插件，篡改包或错误签名 100% 拒绝安装。
- [x] 恶意或死循环插件在超限/超时时仅终止该次调用并标记插件故障，Arke 主进程零崩溃、UI 线程零阻塞。
- [x] 权限沙箱生效：未声明权限的插件无法访问未选中文件、未授权域名或系统敏感目录。
- [x] `compress_excel` 与 `convert_image` 作为官方 R2 插件完成端到端安装与执行验证；`video_preview` / `pdf_preview` 与 VLC/PDFium 能力包行为零回归。
- [x] 全量 6 大扩展面（右键动作+表单、预览/Quick Look、自定义列/徽章/属性、全局搜索/过滤/命令面板、侧边面板声明式 UI、事件钩子/主题图标包）均有端到端自动化测试覆盖。
- [x] 第三方开发者可仅依据公开 `arke-plugin-sdk` + WIT + 文档在本地构建、侧载热重载调试并打包合规插件。

## Out of Scope（明确不做）

- 原生 DLL（`LoadLibrary` / C ABI）进程内插件加载（安全与 ABI 风险不可控）。
- 向插件直接暴露 GPUI 内部渲染对象或任意自定义 Shader/HWND 嵌入（统一走安全声明式 UI 协议与结构化预览结果）。
- 迁出依赖原生 C/C++ DLL 与硬件解码的 `video_preview`（VLC）和 `pdf_preview`（PDFium）。
- 建设中心化动态后端账号/计费/评论服务器（R2 静态索引 + 签名发布即完整满足分发与安全需求）。
