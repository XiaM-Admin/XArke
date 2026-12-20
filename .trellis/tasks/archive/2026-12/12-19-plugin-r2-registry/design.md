# 子任务 2 技术设计：Cloudflare R2 云端插件市场与生命周期 UI

## 1. HTTP 抽象与签名复用

- `crates/plugins` 定义 `HttpClient` trait（`get_text`、`download_resumed`），由 `crates/app` 注入基于 `win_http.rs`（复用系统代理、TLS 与断点续传）的实现；单元测试注入本地 loopback mock HTTP 服务，零外网依赖。
- 签名校验复用 `minisign-verify` 逻辑，支持传入公钥集合：
  - 索引签名 comment：`file:registry.json schema:1`
  - 包签名 comment：`file:<pkg-filename> id:<plugin-id> version:<version>`
  - 官方源固定绑定 `update_sig.rs` 同源内置公钥（或独立插件发布公钥，支持密钥轮换数组）。

## 2. 安全解压与事务性状态机

- ZIP 解压防护：校验每个 entry 规范路径不逃逸目标目录、禁止绝对路径与符号链接、限制最大文件数（512）与最大解压总字节数（64 MiB）。
- 事务状态转换：
  - `Downloading`（持有每插件下载锁，防重复下载写坏 `.part`）→ `Verifying` → `AwaitingConsent`（权限确认）→ `Extracting` → `Activating`（原子 rename `active.json`）→ `Installed`。
  - 任意失败清理临时目录，保留上一激活版本不受影响。
  - 更新时检查 `crate::update::is_replacing()`，主程序自更新替换期间暂停插件安装。

## 3. Settings 与状态存储分离

- **用户跨设备配置**放 `Settings`（`settings.json`）：自定义源列表（`PluginSourceConfig`）、是否开启开发者模式（`plugin_dev_mode`）；`plugins_disabled` 保持原有语义。
- **本机安装态**放 `%LOCALAPPDATA%\Xarke\plugins\state.json`：已安装版本、已授权限快照、来源类型、本地开发目录映射、启用态与熔断错误记录（避免把本机绝对路径污染进导出备份）。

## 4. UI 与状态更新

- 在 `crates/app` 中建立 `PluginService`（GPUI `Global` / `Entity`），封装后台任务调度、下载进度原子快照（参照 `packs::PackProgress`）、状态变更事件广播。
- `workspace_plugins.rs` 订阅 `PluginService`，支持「内置功能 / 已安装 / 插件市场」标签切换、关键词筛选、实时下载进度条与取消、权限查看弹窗与自定义源管理对话框。
