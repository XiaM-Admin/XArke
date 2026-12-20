# 子任务 2：Cloudflare R2 云端插件市场、三层分发源与生命周期 UI

> 所属总任务：`.trellis/tasks/12-19-cloud-plugin-loading/`
> 前置依赖：`12-19-plugin-core-runtime`

## 目标

基于现有 Cloudflare R2（`xarke` 桶）和 `minisign` 验签底座，实现云端插件索引发现、三层信任源管理、断点续传下载、事务性安装/更新/卸载/回滚、「设置 › 插件」市场管理 UI，以及 `cargo xtask` 签名发布工具链。

## 需求

- **R2 静态仓库契约**：
  - 托管于 `https://xarke.180402.xyz/plugins/v1/`（支持构建期环境变量 `ARKE_PLUGINS_BASE_URL` 覆盖）：`registry.json` + `.minisig` 及 `packages/<id>/<version>/<id>-<version>.xarke-plugin` + `.minisig` + `.sha256`。
  - 支持多版本条目与 `min_api_version` / `max_api_version` 筛选，客户端自动过滤并推荐当前 Arke 兼容的最新版本。
- **三层信任与分发源（默认仅开启官方源）**：
  - **官方 R2 源**：强制 Arke 内置 `minisign` 公钥校验索引与插件包，trusted_comment 绑定文件名、插件 ID 与版本号，防止旧包/他包重放。
  - **自定义第三方源**：支持用户在设置页添加/编辑/启停 HTTPS 静态索引 URL 与可选 `minisign` 公钥；未配置公钥的源显式标记风险并二次确认。
  - **本地侧载**：支持导入离线 `.xarke-plugin` zip 或挂载本地开发目录（热重载），UI 显式标记“未签名本地插件”。
- **事务性包管理（`store.rs` / `registry.rs`）**：
  - 复用 `win_http::get_resumed_via` 实现断点续传、取消下载与实时进度上报；离线时自动回退至本地索引缓存并清晰提示。
  - 安装/更新流程：下载 → 验签 & SHA-256 校验 → 安全解压至临时目录（防 Zip Slip 与单文件/总解压体积上限）→ 校验 `plugin.toml` 与权限变更 → 原子写入 `installed/<id>/<ver>/` 并切换 `active.json` → 触发 `PluginRuntime` 热加载。
  - 支持卸载（可选保留/清除插件私有数据）与版本回滚（保留上一版本目录）。
- **权限确认与「设置 › 插件」UI 升级（`workspace_plugins.rs`、`plugin_dialogs.rs`）**：
  - 按总设计 ASCII UI 分区展示：「内置功能」「已安装插件」「插件市场」，顶部提供搜索框、「本地加载」和「源管理」入口。
  - 首次安装或更新新增权限时弹出权限确认模态框（遵循 `modal-dialogs.md`）；更新无新增权限时可直接静默/一键升级。
  - 所有网络请求、验签与解压严禁阻塞 UI 线程。
- **`xtask` 发布工具链（`tools/xtask/src/plugins.rs`）**：
  - 新增 `cargo xtask plugin-validate <dir>`、`plugin-pack <dir>`、`plugin-sign <pkg>`、`plugin-publish [--dry-run]`（生成/更新 `registry.json`、minisign 签名并通过 `cf r2 objects put` 上传至 `xarke` 桶）。

## 验收标准

- [ ] 官方源篡改 `registry.json`、篡改 `.xarke-plugin`、签名不匹配或用旧版本签名重放，均 100% 拒绝安装且不污染本地目录。
- [ ] Zip Slip（`../` 条目）与超限压缩炸弹（zip bomb）在解压阶段被拦截并报错。
- [ ] 本地 mock HTTP 服务下完整跑通：拉取签名索引 → 断点续传下载 → 权限确认 → 安装启用 → 检测新版本更新 → 回滚旧版本 → 卸载。
- [ ] 三层源（官方、自定义第三方源、本地 zip / 本地目录）均在 UI 与单元测试中覆盖，离线状态下展示缓存目录与明确错误提示。
- [ ] `settings.json` 新增源与开发者模式配置通过 `parse_settings` 和 `parse_export` 双向兼容测试，所有 UI 文案来自 locales 且通过 `ui_text_comes_from_locales`。
- [ ] `cargo xtask plugin-validate` / `plugin-pack` / `plugin-publish --dry-run` 正常工作并有单元测试。

## Out of Scope

- 具体扩展点（右键、预览、列、搜索、侧边栏、钩子、主题）在主界面的交互渲染（归属子任务 #3–#8）。
