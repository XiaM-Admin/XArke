# Arke 云端第三方插件平台 — 总体技术设计

## 1. 架构分层与目录结构

为隔离 `wasmtime` / `wasmtime-wasi` 编译开销并保持既有分层清晰，新增两个独立 workspace crate，不破坏现有 `crates/core` / `crates/app` / `tools/xtask` 职责边界：

```text
Arke/
├── crates/
│   ├── plugins/                  # [新增] 宿主引擎、WIT 绑定、权限沙箱、R2 仓库与包管理器
│   │   ├── wit/
│   │   │   └── v1/               # 版本化 WIT 契约（arke:plugin@1.0.0）
│   │   │       ├── types.wit     # 公共类型、错误、文件引用、权限枚举
│   │   │       ├── host.wit      # 宿主导出能力（log/notify/clipboard/op-progress/storage/http）
│   │   │       ├── actions.wit   # 右键动作与声明式参数表单
│   │   │       ├── preview.wit   # 文件预览与 Quick Look 结构化渲染输出
│   │   │       ├── columns.wit   # 自定义列、徽章、属性卡片元数据
│   │   │       ├── search.wit    # 全局搜索源、过滤器、命令面板、文本抽取
│   │   │       ├── ui.wit        # 侧边面板声明式 UI 节点树与事件协议
│   │   │       ├── hooks.wit     # 文件与导航生命周期钩子
│   │   │       └── world.wit     # 分层 world（core / action / preview / full）
│   │   └── src/
│   │       ├── lib.rs            # 对外门面（PluginManager、PluginRegistry）
│   │       ├── manifest.rs       # plugin.toml 解析、版本约束、权限与贡献点校验
│   │       ├── sandbox.rs        # WASI P2 能力构造、路径规范化、域名白名单、资源限额
│   │       ├── runtime.rs        # 共享 Wasmtime Engine、epoch ticker、实例池与调用调度
│   │       ├── store.rs          # 本地安装目录、原子切换、版本回滚、状态持久化
│   │       ├── registry.rs       # R2/自定义源索引拉取、minisign 验签、下载与更新检查
│   │       └── watcher.rs        # 开发者模式本地目录监听与热重载
│   ├── plugin-sdk/               # [新增] 面向第三方开发者的 Rust Guest SDK（含 wit-bindgen 宏与辅助类型）
│   └── app/src/
│       ├── plugins.rs            # 保留内置原生开关（Video/PDF）+ 桥接 PluginManager 全局服务
│       ├── workspace_plugins.rs  # 升级为「内置 / 已安装 / 插件市场 / 源管理」面板
│       ├── plugin_dialogs.rs     # [新增] 权限确认弹窗、声明式参数表单弹窗
│       ├── plugin_ui.rs          # [新增] 声明式 UI 树 → GPUI 原生组件渲染器
│       └── (各扩展点接入模块)   # explorer_menu / explorer_preview / explorer_details /
│                                 # properties / global_search / commands / workspace_sidebar / theme
├── plugins/                      # [新增] 官方云端参考/迁移插件源码（独立 Cargo workspace，target=wasm32-wasip2）
│   ├── compress-excel/           # 迁出原 CompressExcel
│   ├── convert-image/            # 迁出原 ConvertImage
│   └── examples/                 # 官方示例（预览/列/搜索/侧边栏/主题包）
└── tools/xtask/src/
    └── plugins.rs                # [新增] cargo xtask plugin-{validate,pack,sign,publish}
```

## 2. 插件包格式与本地存储布局

### 2.1 插件包格式（`.xarke-plugin`，标准 ZIP）

```text
<plugin-id>-<version>.xarke-plugin
├── plugin.toml          # 必填：清单（ID、semver、api_version、权限、贡献点、本地化名称/描述）
├── plugin.wasm          # 逻辑插件必填（wasm32-wasip2 组件）；纯主题/图标包可省略
├── icon.svg             # 可选：插件图标（经安全 SVG 清洗，禁脚本与外链）
├── locales/             # 可选：zh-CN.json / en.json 等多语言文案
└── assets/              # 可选：主题 token JSON、文件图标 SVG 映射等静态资源
```

### 2.2 本机目录布局（`%LOCALAPPDATA%\Xarke\plugins\`）

```text
%LOCALAPPDATA%\Xarke\plugins\
├── state.json                         # 已安装插件列表、当前激活版本、启用态、已授权限、来源、自定义源列表
├── cache/
│   ├── registries/<source-hash>.json  # 索引缓存与 ETag/更新时间（离线回退）
│   └── downloads/<id>-<ver>.part      # 断点续传临时文件
├── installed/
│   └── <plugin-id>/
│       ├── <version>/                 # 解压后的不可变版本目录（支持快速回滚到上一版本）
│       └── active.json                # 原子重命名切换当前激活版本与上次版本指针
└── data/
    └── <plugin-id>/                   # WASI 唯一预打开的插件私有持久化目录（kv/配置/临时文件）
```

## 3. Cloudflare R2 静态仓库契约与三层信任模型

### 3.1 R2 对象布局（复用 `xarke` 桶：`https://xarke.180402.xyz/plugins/`）

```text
plugins/
├── v1/
│   ├── registry.json                  # 全量插件目录（最新与历史兼容版本、摘要、图标 URL、权限摘要、sha256）
│   ├── registry.json.minisig          # Arke 发布私钥签名，trusted_comment: "file:registry.json schema:1"
│   └── packages/
│       └── <plugin-id>/
│           └── <version>/
│               ├── <id>-<version>.xarke-plugin
│               ├── <id>-<version>.xarke-plugin.minisig  # trusted_comment: "file:<name> id:<id> version:<ver>"
│               └── <id>-<version>.xarke-plugin.sha256
```

### 3.2 三层信任与验签流转

```text
安装请求
  ├── [Tier 1: 官方 R2 源（默认开启）]
  │     └── 强制校验内置公钥 minisign(registry.json) + minisign(.xarke-plugin) + sha256
  │         └── 验签失败立即拒绝并删除临时文件
  ├── [Tier 2: 自定义第三方源（用户手动添加）]
  │     ├── 配置了自定义公钥 → 强制 minisign 验签 + sha256
  │     └── 未配置公钥 → 仅 HTTPS + sha256，UI 标红“未签名第三方源”，首次安装二次确认
  └── [Tier 3: 本地侧载（.xarke-plugin zip / 本地开发目录）]
        └── 校验 plugin.toml + wasm 组件结构，UI 标黄“本地开发/未签名插件”
              ↓（三层最终全部汇入同一门禁）
  [权限审核与差异对比] → 用户确认授权 → 事务解压至 installed/<id>/<ver> → 原子更新 active.json → 热加载注册贡献点
```

## 4. WASM Component Model 安全沙箱与资源隔离

- **默认拒绝（Deny-by-default）**：
  - `WasiCtx` 默认不挂载任何宿主磁盘目录、不继承环境变量、不开启 socket。
  - 私有目录仅挂载 `%LOCALAPPDATA%\Xarke\plugins\data\<id>\`，并经过路径规范化校验防符号链接逃逸。
  - **按调用临时授权（Scoped File Capability）**：仅当用户在右键/预览/属性等交互中显式选中文件时，宿主通过受控文件句柄/只读流或限定目录只读视图提供访问；写文件操作必须声明 `fs.write_selected` 或 `fs.create_sibling`，且所有“覆盖原文件”类写入由宿主侧提供原子临时文件提交与可选备份机制（供 `compress_excel` 等安全使用）。
  - **网络白名单**：未声明 `net.hosts = ["api.example.com"]` 的插件完全无网；已声明的通过宿主 `host::http_fetch` 代理转发（走 Arke 的 `win_http` + 系统代理 + 强制 HTTPS + 域名精确匹配 + 响应体积上限）。
- **防卡死与防 OOM**：
  - 共享 Wasmtime `Engine` 启用 `epoch_interruption(true)`，后台单线程每 50ms 递增 epoch：
    - 预览 / 列求值 / 搜索单次调用默认超时 `2s`（可随取消令牌提前中断）；
    - 右键批处理动作默认单任务上限 `5min`（支持用户点击 OpCenter 取消按钮立即置 deadline=0 中断）。
  - `ResourceLimiter` 限制单插件实例最大线性内存（默认 `128 MiB`，声明 `high_memory` 且用户确认后最高 `512 MiB`）与最大表/实例数。
  - 任意插件 Trap / 超时 / OOM 仅标记该次调用失败并记录连续失败次数，超过阈值自动熔断（`Faulted` 状态），在设置页提供错误详情与一键重载，绝不拖垮 Arke 主进程。
- **并发与锁规范**：遵循项目规范全部使用 `parking_lot::{Mutex, RwLock}`，严禁在 UI 线程执行 Wasm 编译/实例化/网络/磁盘哈希操作。

## 5. 六大扩展点数据流与宿主集成

1. **右键动作 + 声明式参数表单（`explorer_menu.rs`、`plugin_dialogs.rs`）**
   - 入口：右键打开菜单时，仅用内存中的 `manifest` 规则（扩展名、文件/文件夹类型、单选/多选）做零成本同步匹配，**不在建菜单时执行 WASM**。
   - 交互：若动作声明了 `form` schema，先弹出 GPUI 模态表单（符合 `modal-dialogs.md`），提交后派发后台线程进入 `PluginHost::invoke_action`，同步对接 `OpCenter` 进度/取消与 Toast 通知。
2. **文件预览与 Quick Look（`explorer_preview.rs`）**
   - 入口：当文件后缀匹配已启用插件的 `previewers` 且未命中用户强制优先的原生预览时，沿用现有 80ms 防抖与后台线程管道，传入只读文件读取能力与目标视口尺寸/缩放信息。
   - 出口：插件返回 `PreviewOutput`（`PlainText` / `Code{lang}` / `Markdown` / `Table{columns, rows}` / `Svg` / `PngBytes` / `KeyValues` / `Unsupported`），由 GPUI 原生绘制，SVG 经既有 `resvg` 安全渲染；超时/报错无缝回退默认大图标详情页。
3. **自定义列、徽章与属性元数据（`explorer_details.rs`、`properties.rs`、`prefs.rs`）**
   - 列模型扩展：`ColId` 抽象为 `Builtin(Col) | Plugin { plugin_id, column_id }`，向后兼容既有 `settings.json` 中的列顺序与宽度配置。
   - 求值管道：参照 `LinkTargets` 的 `(generation, version)` 模式，仅对当前目录可见区间 + 预取窗口批量调用 `evaluate-columns(paths)`，结果按 `(path, mtime, size)` 存入进程内 LRU 缓存，目录切换时立即取消旧批次。
4. **全局搜索源、过滤与命令面板（`global_search.rs`、`explorer_filters.rs`、`commands.rs`）**
   - 全局搜索：插件可注册触发前缀（如 `git:`）或全局参与标记，搜索框防抖后并发派发带 500ms 预算的异步查询，结果以独立分区或按相关性融合展示。
   - 命令面板：动态合并内置 `COMMANDS` 与插件声明命令（ID 命名空间 `plugin:<plugin_id>:<cmd_id>`），快捷键复用 `Settings::shortcuts` 存储。
5. **独立侧边面板与声明式 UI（`workspace_sidebar.rs`、`workspace_rail.rs`、`plugin_ui.rs`）**
   - 仅在用户展开某个插件面板时惰性实例化其 UI 状态；宿主下发当前目录/选中项快照，插件返回声明式 `UiNode` 树（限定安全组件集）；用户交互回传 `UiEvent{widget_id, payload}`，插件返回新树或增量补丁（或触发宿主动作：导航目录、选中文件、弹窗提示）。
6. **文件事件钩子与主题/图标包（`explorer_ops.rs`、`theme.rs`、`assets.rs`）**
   - 事件钩子采用“事后异步只读广播”（fire-and-forget 队列 + 合并节流），永不阻塞复制/移动/重命名/删除主流程。
   - 主题/图标包允许无 `.wasm` 的纯数据插件：校验 JSON token 完整性与对比度底线后注册进主题列表，卸载时自动回退至默认主题。

## 6. 「设置 › 插件」页面 ASCII UI 示意

```text
+-------------------------------------------------------------------------+
| 设置 › 插件                                  [本地加载...] [源管理(1)]  |
+-------------------------------------------------------------------------+
| [ 内置功能 ]   [ 已安装 (4) ]   [ 插件市场 ]         [ 搜索插件...    ] |
+-------------------------------------------------------------------------+
| 内置原生功能（与引擎能力包联动）                                        |
|  [▶] 视频预览 (VLC)                                          [● 开启]  |
|  [📄] PDF 预览 (PDFium)                                      [● 开启]  |
+-------------------------------------------------------------------------+
| 已安装的云端 / 第三方插件                                               |
|  [🗜] 压缩 Excel (official.compress-excel)  v1.0.0 · 官方签名           |
|      优化 .xlsx 体积并保留备份        [权限] [有更新 1.1.0] [●] [卸载]  |
|  [🖼] 转换图片 (official.convert-image)     v1.0.0 · 官方签名           |
|      批量转换 PNG/JPG/WebP/BMP        [权限]                [●] [卸载]  |
|  [🔧] Git 状态列 (dev.git-columns)          v0.3.0 · 本地开发 · 热重载  |
|      在文件列表中显示 Git 状态列      [权限] [重载]         [●] [卸载]  |
+-------------------------------------------------------------------------+
```

点击「安装」或权限升级时的确认弹窗示意：

```text
+-------------------------------------------------------+
| 安装插件：压缩 Excel (v1.0.0)                         |
| 来源：官方 R2 仓库（已通过 minisign 签名校验）        |
|-------------------------------------------------------|
| 该插件请求以下权限：                                  |
|  • 读取当前选中的文件（仅 .xlsx）                     |
|  • 在源文件同目录创建备份并原子替换                   |
|  • 显示任务进度与通知                                 |
|  ✗ 无网络访问权限    ✗ 无全盘读写权限                 |
|-------------------------------------------------------|
|                           [ 取消 ]    [ 确认并安装 ]  |
+-------------------------------------------------------+
```

## 7. 存量功能迁移与兼容性设计

- **Settings 兼容性（遵循 `settings-json.md`）**：
  - `Settings::plugins_disabled` 保持原有字段与未知 key 透传行为不变，继续控制保留的内置插件（`video_preview`、`pdf_preview`）。
  - 新增 `Settings::plugin_sources`、`Settings::plugin_dev_mode` 等字段均带 `#[serde(default)]`，新增枚举带 `#[default] #[serde(other)]` 兜底，迁移逻辑同时覆盖 `parse_settings_with` 与 `parse_export`。
- **`compress_excel` 与 `convert_image` 零断档迁出策略**：
  1. 在 `plugin-migrate-builtins` 中，先将 `crates/core/src/excel_compress.rs` 与 `crates/core/src/image_convert.rs` 编译并发布为官方云端 WASM 插件 `official.compress-excel`、`official.convert-image`（两者均复用纯 Rust 核心算法，不重复写业务）。
  2. 老用户升级首次打开 Arke 时，检测旧 `plugins_disabled`：
     - 若老用户原本未禁用且本机未安装对应云端插件，在「设置 › 插件」顶部显示非侵入式迁移提示条（一键安装两个官方插件）；同时在离线状态下清晰告知可离线导入 `.xarke-plugin`。
     - 若老用户原本禁用了其中某项，记录为不推荐安装/默认关闭状态。
  3. 验证等价测试与 R2 线上包可用后，再移除 `crates/app` 中硬编码的 `compress_excel` / `convert_image` 内置弹窗与菜单硬编码分支，让两者完全走统一云端插件通道。

## 8. 风险、权衡与回滚策略

- **二进制体积与编译耗时**：引入 `wasmtime` 会使 release exe 增大约 10–15 MB；通过独立 crate `crates/plugins` + 关闭不需要的 `wasmtime` feature（如禁用 `wat` 文本解析器、禁用调试符号生成、关闭旧版 WASI P1 若不需要），并在 `Cargo.toml` 做好特性裁剪，将体积与编译增量压到最低。
- **WIT 向后演进**：遵循 Zed 模式，WIT 目录按主版本快照（`wit/v1/`），插件清单显式声明 `api_version = "1.0"`；v1 内仅允许向后兼容增量扩展，破坏性变更升 `v2` 并通过宿主双版本适配器兼容旧插件。
- **分阶段回滚**：每个子任务独立提交、独立测试与归档；在完成 `plugin-migrate-builtins` 的切换前，原有内置 `compress_excel` / `convert_image` 与全部现有功能完全不受影响，任何阶段均可安全回滚。
