# PRD：产品显示名从 Arke 改为 Xarke

## 目标

把用户可见的产品身份从 **Arke** 改为 **Xarke**，让窗口、托盘、关于页、安装包、开始菜单、文件说明和本地化文案统一使用新名字；内部 crate、模块、环境变量等代码标识保持不变，避免一次无收益的大规模重命名。

## 背景与已确认事实

- 用户已确认范围：**只改产品/应用显示名**，不改 `arke-core` / `arke-app` 等代码包名。
- 品牌名统一为 **Xarke**（首字母大写；命令行/文件名用小写 `xarke`）。
- 当前用户可见名称分布：
  - 窗口与托盘：`crates/app/src/explorer.rs` 的兜底标签 `"Arke"`，`crates/app/src/main.rs` 的窗口 `title: Some("Arke")`，`crates/app/src/tray.rs` 的托盘提示（固定 4 字符缓冲区）。
  - 关于/设置/本地化：`crates/app/locales/app.yml` 约 538 行含 `Arke`（主题名、背景名、关于文案、错误提示等，7 种语言）。
  - 安装器：`installer/arke.iss` 的 `AppName`、`AppVerName`、`DefaultDirName={autopf}\Arke`、`arke.exe`、开始菜单/桌面快捷方式、卸载显示名、`OutputBaseFilename=arke-…-setup`。
  - Windows 资源：`crates/app/arke.rc` 的 `CompanyName`、`FileDescription`、`ProductName`、`OriginalFilename=arke.exe`。
  - 更新链路：`crates/app/src/update.rs` 与 `tools/xtask/src/main.rs` 使用 `arke-<version>[-arm64].exe`、`arke-<version>[-arm64]-setup.exe`、`arke-<version>-notes.md` 作为发行资产名；`is_exe_for` 精确匹配该前缀。
- 数据目录由 `crates/app/src/paths.rs` 的 `APP_DIR = "Arke"` 决定：`%APPDATA%\Arke`（设置、工作区、历史）、`%LOCALAPPDATA%\Arke`（日志、索引、缩略图、下载的更新）、`%TEMP%\Arke`（远程下载）。
- 安装器使用固定 `AppId={{3593FF9D-…}}`；同 AppId 的新安装包会覆盖升级现有安装。
- 文件夹关联（“在 Arke 中打开”）写入 `HKCU\Software\Classes\...`，命令指向当前 exe 路径。

## 需求

- R1 窗口标题、任务栏/托盘提示、关于页、通知和所有本地化文案显示 **Xarke**，不再出现用户可见的 “Arke”。
- R2 生成的可执行文件名为 `xarke.exe`；Windows 版本资源的产品名、文件说明、原始文件名为 Xarke / xarke.exe。
- R3 安装包显示名为 Xarke，默认安装目录为 `%LOCALAPPDATA%\Programs\Xarke`（或 Program Files 下 `Xarke`），开始菜单/桌面快捷方式名为 Xarke，卸载列表显示 Xarke；安装包文件名使用 `xarke-…-setup.exe`。
- R4 发行资产（exe、setup、notes）改为 `xarke-*`，更新器能识别新名字并完成自更新。
- R5 主题名、背景名等品牌化文案（如 “Xarke orange”“Xarke 文件管理器”）同步改名。
- R6 安装/升级后不留下指向旧 `arke.exe` 的快捷方式；同 AppId 覆盖安装时清理旧 exe。
- R7 现有用户的设置、工作区、历史、缓存和文件夹关联在升级后仍可用（迁移策略见开放问题）。

## 验收标准

- [ ] 全新安装后：窗口标题、托盘提示、关于页、开始菜单、设置 › 应用、卸载列表均显示 Xarke；安装目录内只有 `xarke.exe`。
- [ ] `xarke.exe --version` / API / 更新检查正常工作，更新器能发现并安装 `xarke-*` 资产。
- [ ] 从旧版 Arke 覆盖安装后：设置、工作区、历史仍在；文件夹关联仍指向可执行文件；开始菜单没有残留的 Arke 快捷方式。
- [ ] 7 种语言的 `app.yml` 中不再有用户可见的 “Arke”；i18n key 数量不缺失。
- [ ] `cargo xtask build nightly --arch x64` 产出 `dist/xarke-<version>.exe` 与 `xarke-<version>-setup.exe`（有 Inno 时）。

## 不在范围内

- 重命名 Rust crate、模块、环境变量（`ARKE_*`）、单实例管道、内部日志文件名。
- 更换图标、配色或视觉设计。
- 数据格式变更。

## 开放问题（阻塞）

- 旧版 Arke 的自动更新与现有用户数据如何过渡？见待确认问题。
