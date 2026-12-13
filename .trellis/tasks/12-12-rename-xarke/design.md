# 设计：Arke → Xarke 产品显示名迁移

## 1. 命名契约

| 层面 | 新值 | 说明 |
| --- | --- | --- |
| 产品名（UI/文档） | `Xarke` | 所有用户可见文案、窗口标题、托盘、关于页 |
| 发布/安装的可执行文件 | `xarke.exe` | `dist/xarke-<version>[-arm64].exe`；安装到 `{app}\xarke.exe` |
| 发行资产前缀 | `xarke-` | exe / setup / notes / changelog |
| 安装器显示名 | `Xarke` | AppId 不变，覆盖升级 |
| 安装目录 | `{autopf}\Xarke` | 仅影响全新安装；已有安装沿用注册表里的 `{app}` |
| 数据目录 | `%APPDATA%\Xarke` / `%LOCALAPPDATA%\Xarke` | 首次启动从 `Arke` 迁移 |
| 单实例管道 | `\\.\pipe\xarke…` | 避免新进程把请求交给仍在运行的旧版 |
| 内部 crate / bin / 模块 | `arke-core`、`arke-app`、`arke` | 不改；发行时只改复制出的文件名 |

历史值统一由常量表示：`Arke`、`arke.exe`、`arke-*`、`%APPDATA%\Arke`，只用于迁移与兼容。

## 2. 品牌常量与 UI 文案

- 扩展 `crates/app/src/brand.rs`：
  - `pub(crate) const NAME: &str = "Xarke";`
  - `pub(crate) const EXE: &str = "xarke.exe";`
  - `pub(crate) const DIR: &str = "Xarke";`
  - `pub(crate) const LEGACY_NAME/DIR: &str = "Arke";`
  - `pub(crate) const LEGACY_EXE: &str = "arke.exe";`
- 替换用户可见的 `"Arke"` 字面量：窗口标题（`main.rs`）、标签页兜底（`explorer.rs`、`workspace_pages.rs`）、托盘窗口名与提示（`tray.rs`）、关于页（`workspace_settings.rs`）、卸载标题（`uninstall.rs`）、API/更新/引擎错误文案（`api.rs`、`packs.rs`、`video_host.rs`）、shell 集成显示名（`win_openinfolder.rs`、`win_folder_visit.rs`）、HTTP User-Agent（`win_http.rs`）。
- 托盘提示改为写入完整 `NAME`（当前 `zip("Arke")` 会截断成 4 字符）。
- `crates/app/locales/app.yml`：只把**值**里的 `Arke` 换成 `Xarke`（约 538 行），key（如 `accent.arke`）保持不变；7 种语言同步。
- 不改变内部窗口类名（`ArkeWindow`、`ArkeTray`、`ArkeClipboardOwner` 等），避免无收益的 shell/测试改动。

## 3. 数据目录迁移

`paths.rs`：

- `APP_DIR = brand::DIR`（`"Xarke"`），保留 `LEGACY_APP_DIR = "Arke"`。
- 新增 `migrate_legacy_profile()`，只在正常 GUI 启动路径调用一次，且排在 `crashlog::init`、settings 读取、单实例管道创建之前：
  1. 对 `%APPDATA%` 与 `%LOCALAPPDATA%`：若 `Xarke` 不存在且 `Arke` 存在，先 `fs::rename`。
  2. rename 失败时：roaming 目录递归复制（设置、工作区、历史都是小文件）；local 目录不复制大缓存，保留旧目录并记录日志（索引/缩略图会重建）。
  3. 把 `Xarke\arke.log` 改名为 `Xarke\xarke.log`（存在且目标不存在时）。
- 迁移失败不阻塞启动；新目录优先。
- `--bench index` 不调用迁移（其文档承诺不碰真实配置）；`--uninstall` 不迁移，卸载按当前 `Xarke` 目录清理（正常首启已把旧目录改名，目录校验仍接受 `Arke`）。

## 4. 更新链路与桥接版本

`update.rs`：

- 新增 `ASSET_PREFIX = "xarke"`；`is_exe_for` 接受 `xarke-<version><suffix>.exe`，并兼容 `arke-<version><suffix>.exe`（桥接期）。
- `notes_asset` 使用 `xarke-`；`pick` 仍按 channel/version/arch 选择。
- `ARCH_SUFFIX` 不变。
- 已安装副本仍通过 `unins000.exe` 判定；升级用 setup。

`tools/xtask`：

- `exe_name` / `setup_name` / `notes_asset` 改为 `xarke-` 前缀；`dist` 主产物为 `xarke-*`。
- `cmd_build` 仍构建 `--bin arke`，复制到 `dist/xarke-<version>[-arm64].exe`；安装器 `DestName=xarke.exe`。
- 新增 `--legacy-assets`（`build` / `publish` / `prebuilt`）：
  - 为每个主产物生成同字节的 `arke-*` 别名（exe、setup）。
  - 为别名单独写 `<alias>.sha256`（sidecar 内含文件名）并用别名做 minisign trusted comment 签名，生成 `<alias>.minisig`。
  - notes/changelog 同时上传 `arke-<version>-notes.md` 等旧名及签名。
  - 旧版更新器据此完成最后一次自动升级；下一版不再带该参数。
- `cmd_publish` 的 release 名称改为 `Xarke {version}`。

## 5. 安装器与 Windows 资源

`installer/arke.iss`（文件名保留）：

- `AppName`、`AppVerName`、`VersionInfoProductName`、`UninstallDisplayName`、快捷方式/`[Run]` 描述改为 Xarke。
- `DefaultDirName={autopf}\Xarke`；`OutputBaseFilename=xarke-…-setup`；`UninstallDisplayIcon={app}\xarke.exe`。
- `[Files] DestName: "xarke.exe"`。
- `[InstallDelete]`：`{app}\arke.exe`、`{autoprograms}\Arke.lnk`、`{autodesktop}\Arke.lnk`、`{userstartup}\Arke.lnk`。
- `CloseApplicationsFilter` 同时匹配 `arke.exe` 与 `xarke.exe`。
- `PrepareToInstall` / 卸载先运行存在的 `xarke.exe`，否则 `arke.exe`，参数不变。
- `AppId` 保持 `{{3593FF9D-…}}`，确保覆盖升级而不是并存。

`.github/workflows/release.yml`：尺寸预算的 `dist/arke-*.exe` glob 改 `dist/xarke-*.exe`；桥接版本在 build 与 publish 两个 job 的 xtask 参数里加 `--legacy-assets`，下一版移除。

`crates/app/arke.rc`：`CompanyName`、`FileDescription`、`ProductName` 改为 Xarke；`InternalName=xarke`、`OriginalFilename=xarke.exe`。

## 6. 快捷方式、文件夹关联、单实例

- `win.rs`：`Arke.lnk` → `Xarke.lnk`；新增 `remove_legacy_shortcuts()`，启动时删除 `Startup\Arke.lnk` 与 `Programs\Arke.lnk`（只按名字，目标是我们自己的旧快捷方式）。
- 设置里的 autostart/start-menu 每次启动按当前设置重写，因此新快捷方式会指向 `xarke.exe`；旧快捷方式由上面的清理删除。
- 文件夹关联：`folder_handler::Handler::sync` 每次启动按设置重写 `DelegateExecute`/命令到当前 exe，无需单独迁移；设置关闭时不动作。
- `instance.rs` 管道名改为 `xarke…`，新旧版本不会互相接管；升级安装器会先让旧进程退出。

## 7. 兼容与回滚

- 旧版 `Arke 0.42` 通过 `arke-*` 桥接资产升级到 `Xarke 0.43`；`Xarke 0.44` 起只发 `xarke-*`。
- 0.43 的安装器用同一 AppId 覆盖旧安装，删除旧 exe/快捷方式，保留 `{app}` 与用户数据。
- 数据迁移是单向 rename；回滚到 Arke 0.42 时旧目录已不存在，需要手动把 `Xarke` 改回 `Arke`（记录在 release notes）。
- 若桥接发布遗漏 `arke-*` 资产，旧版只是不再自动更新，不影响新安装。

## 8. 测试与验证

- 单元测试：
  - `paths::migrate_legacy_profile`：临时 APPDATA/LOCALAPPDATA，验证 rename、目标已存在不覆盖、roaming 复制回退、旧日志改名。
  - `update::is_exe_for` 同时接受 `xarke-` 与 `arke-`；notes 名称。
  - xtask `exe_name`/`setup_name`/notes 及 `--legacy-assets` 别名与 sidecar 名称。
  - `win.rs` 快捷方式路径与 legacy 清理。
  - `uninstall` 目录校验接受新旧名字；正常首启迁移后旧目录已不存在，卸载计划按 `Xarke` 清理。
- 手工：全新安装、旧版覆盖安装、托盘/关于/开始菜单/卸载显示名、文件夹关联、自动更新桥接。
- 本机无 Inno Setup，安装器编译与升级矩阵记录为未验证，交由 CI/有 Inno 的机器执行。
