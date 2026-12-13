# 实施计划：Arke → Xarke 产品显示名

## 前置

- [x] 用户已确认范围：只改产品/应用显示名，crate 与内部 bin 名不变。
- [x] 用户已确认过渡：无缝迁移（数据自动迁移 + 一个版本双资产桥接）。
- [ ] 依赖：`cf`/R2 与本次无关；安装器验证需要 Inno Setup 6.7.4+（本机没有）。

## 有序实施

1. **品牌常量与文案**
   - [x] `brand.rs` 增加 `NAME`/`DIR`/`ASSET_PREFIX`/`LEGACY_*`/`DROP_DIR` 常量（`EXE` 未用，未保留）。
   - [x] 替换 `main.rs`、`explorer.rs`、`workspace_pages.rs`、`tray.rs`、`workspace_settings.rs`、`uninstall.rs`、`api.rs`、`packs.rs`、`video_host.rs`、`win_http.rs`、`win_openinfolder.rs`、`win_folder_visit.rs` 的用户可见 `Arke`。
   - [x] `tray.rs` 托盘提示写完整 `Xarke`（不再按 4 字符截断）。
   - [x] `app.yml` 全部 `Arke` 值替换为 `Xarke`，key 不动；7 语言 key 数不变。
   - [x] 更新 README/docs 中的产品名（保留 `ArkeFolder`/`ArkeAsk`/`ArkeWindow` 等 API 标识）。

2. **数据目录迁移**
   - [x] `paths.rs`：`APP_DIR = "Xarke"`，新增 legacy 常量与 `migrate_legacy_profile()`。
   - [x] 正常 GUI 启动在 `crashlog::init` 之前调用；`--bench index` 跳过。
   - [x] roaming rename 失败时递归复制；local rename 失败不复制大缓存。
   - [x] 迁移 `arke.log` → `xarke.log`（目标不存在时）。
   - [x] `vlc_runtime.rs` 的能力包缓存路径改用 `paths::local_dir()`，随目录一起迁移。
   - [x] `uninstall.rs` 标题改 Xarke；目录校验接受遗留 `Arke`；卸载计划清当前 `Xarke` 目录（迁移后旧目录已不存在）。

3. **单实例与快捷方式**
   - [x] `instance.rs` 管道名 `arke` → `xarke`（保留 `-dbg` 与 session/user）。
   - [x] `win.rs` 快捷方式文件名 `Arke.lnk` → `Xarke.lnk`。
   - [x] 新增 `remove_legacy_shortcuts()`，正常启动时删除 Startup/Programs 下的 `Arke.lnk`。
   - [x] `folder_handler` 不改逻辑；确认启动时 `sync` 会用新 exe 重写。

4. **更新器**
   - [x] `update.rs`：`xarke-` 资产名；`is_exe_for` 兼容 `arke-`；notes 改 `xarke-`。
   - [x] 更新相关单测与 live 测试的期望名。
   - [x] `win_http` User-Agent 改 `Xarke/<version>`。

5. **xtask 与发布桥接**
   - [x] `exe_name`/`setup_name`/`notes_asset` 改 `xarke-`。
   - [x] `cmd_build` 输出 `dist/xarke-…exe`，安装器 `DestName=xarke.exe`。
   - [x] `--legacy-assets`：生成 `arke-*` 同字节别名 + 独立 `.sha256`；publish 时为别名单独签名，notes/changelog 双名。
   - [x] `prebuilt`/`publish` 识别并上传别名；release 名称 `Xarke {version}`。
   - [x] xtask 单测更新（资产名、别名、签名 trusted comment）。

6. **安装器与资源**
   - [x] `installer/arke.iss`：AppName/VerName/DefaultDirName/OutputBaseFilename/图标/卸载名/快捷方式/`[Run]`/`PrepareToInstall`/`CloseApplicationsFilter`/`[InstallDelete]` 全部改 Xarke；AppId 不变；`[InstallDelete]` 含 `{userstartup}\Arke.lnk`。
   - [x] `.github/workflows/release.yml`：尺寸预算 glob 改 `xarke-*`；桥接版本 build/publish 加 `--legacy-assets`（下一版移除）。
   - [x] `arke.rc`：ProductName/FileDescription/CompanyName/InternalName/OriginalFilename 改 Xarke。
   - [x] `build.rs` 若有硬编码名称（rc 模板变量）同步。

7. **变更记录与文档**
   - [x] 新增 `.changeset/xarke-rename.md`（minor，说明品牌、数据迁移、桥接资产）。
   - [x] 更新 `README.md` 安装/更新/数据目录章节（`%APPDATA%\Xarke`、`xarke.exe`、`xarke-*`）。
   - [x] 更新 `.trellis/spec/arke-app/backend/` 中涉及名称/路径的约定（如 `capability-packs.md` 的 `%LOCALAPPDATA%\Arke`）。

## 验证命令

```powershell
cargo fmt --all --check
cargo test -p arke-app --bin arke -- paths:: --test-threads=1
cargo test -p arke-app --bin arke -- update:: --test-threads=1
cargo test -p xtask
cargo xtask i18n status
cargo xtask build nightly --arch x64
cargo xtask build nightly --arch x64 --legacy-assets   # 检查 dist 双资产
```

- 构建后检查：`dist/xarke-<v>.exe`、`dist/arke-<v>.exe`、两者 `.sha256`；publish 后检查两者 `.minisig`、`dist/arke-<v>.md` 与 `dist/xarke-<v>.md`。
- 安装器（有 Inno 的机器）：
  - 全新安装 → `Xarke` 快捷方式/卸载项/`xarke.exe`。
  - 覆盖旧版 → 同一 AppId、旧 `arke.exe` 与 `Arke.lnk` 被删除、设置保留。
- 手工：干净配置启动后 `%APPDATA%\Xarke\settings.json` 存在；旧配置升级后设置/工作区/历史仍在；文件夹关联仍生效；托盘/关于/窗口标题为 Xarke。

## 风险文件与回滚点

- 高风险：`paths.rs`（启动早期迁移）、`update.rs`（旧版桥接）、`installer/arke.iss`（AppId/删除旧文件）、`tools/xtask`（签名与别名）。
- 回滚点 1：只改文案与资源，不动路径/更新（可先发布纯显示改名）。
- 回滚点 2：数据迁移前备份 `%APPDATA%\Arke` 与 `%LOCALAPPDATA%\Arke`；迁移为 rename，可手工改回。
- 回滚点 3：桥接资产用 `--legacy-assets` 开关控制，下一版直接不带。

## 交付前检查

- [x] `prd.md` 验收项逐条有验证记录（安装器项注明未本机验证）。
- [x] spec 已更新名称/路径约定。
- [x] 变更记录覆盖数据迁移与桥接发布。
- [x] 本地 `cargo fmt`/目标测试通过；历史 clippy 告警不扩大处理。
