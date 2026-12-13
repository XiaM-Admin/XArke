# 能力包按需分发：外置 VLC 与 PDFium 载荷

## Goal

把 VLC 与 PDFium 两份已压缩运行时载荷从 `arke.exe` 内嵌改为按需下载（Cloudflare R2 分发），
让默认安装包从当前的 56.2 MB / 便携版 97.8 MB 降下来，同时保持现有播放与 PDF 预览能力
（包括首次使用体验、离线/内网可用性和许可证义务）。

## 背景与已核实事实

- 当前发布物（`dist/`，0.41.0）：便携 `arke-0.41.0.exe` 97.8 MB，`arke-0.41.0-setup.exe` 56.2 MB。
- 内嵌载荷：
  - `crates/app/assets/vlc/x64/payload.zip` 36.79 MB；`arm64/payload.zip` 34.02 MB。
  - `crates/app/assets/pdfium/x64/payload.zip` 3.85 MB（`pdfium.dll` 解压后 7.50 MB）。
  - 两者都由 `crates/app/build.rs` 以 `include_bytes!` 嵌入，分别开关 `arke_vlc_payload` /
    `arke_pdfium_payload`；`dev` 之外的 channel 缺包会直接构建失败。
- 两份载荷都是已压缩 zip，Inno 的 lzma2 无法再压，所以它们几乎 1:1 进入安装包。
- 现有运行时准备逻辑已经具备大部分需要的机制：
  - `crates/app/src/vlc_runtime.rs`：manifest 校验、逐文件 sha256、staging→rename 发布、
    身份锁、use marker；缓存根 `%LOCALAPPDATA%\Arke\runtimes\vlc\<version>\<arch>\<hash>\`。
  - `crates/app/src/pdf_runtime.rs`：`%LOCALAPPDATA%\Arke\pdfium\<version>-<arch>\`，
    校验 `pdfium.dll` 的固定 sha256 后再发布。
  - 两者都**不在 Arke 进程内加载**：VLC 在 `video_host` 子进程、PDFium 在 `pdf_host` 子进程加载。
- 更新器（`crates/app/src/update.rs`）从 GitHub Releases 取资产，安装前用 `update_sig::verify`
  按 `更新的 EXE + 版本号` 校验签名；`is_replacing()` 已经在替换窗口内阻止新的 video host 启动。
- **R2 分发已就绪（2026-12-12 核实）**：
  - 本机 `cf` CLI 1.1.0 已登录；账号下已有桶 `xarke`（当前为空），无需新建。
  - 桶的公开入口：自定义域 `xarke.180402.xyz`、`xarke.370888.xyz` 均为 enabled，
    公开 GET 与 `Range`（206）已用探针对象验证，探针已删除。
  - 上传：`cf r2 objects put <key> --bucket-name xarke --file <zip> --content-type application/zip`；
    键中的 `/` 原样保留（已实测），删除需要 `--force`。
  - 两份 `payload.zip` 已在 git 跟踪（`crates/app/assets/{vlc,pdfium}/<arch>/`），CI 不联网也能产出包。


## Requirements

- R1. **能力包抽象**：引入 `capability`（或 `packs`）模块，包 ID 为 `vlc`、`pdfium`，每个包带
  `version + arch + 文件清单 + 每文件 sha256 + 包级 sha256`。EXE 内只记录每个包的预期身份，
  不记录整包内容。
- R2. **默认构建不内嵌载荷**：发行构建去掉两份 `include_bytes!`；`arke.exe` 应回落到约 57 MB。
  开发构建允许缺包（保持现有 `dev` 行为）。
- R3. **按需下载**：首次使用视频/PDF 预览且本地无有效包时，从 R2 拉取该包：
  - 断点续传（`.part`）、可取消、失败分类（无网/404/校验失败/磁盘不足）并重试；
  - 下载在后台线程，不阻塞 UI；进度可显示在 Quick Look 卡片内。
- R4. **校验后才可用**：下载完成先校验包级 sha256，再解压、逐文件校验，再原子发布；
  校验失败删除临时文件并报可读原因，绝不加载未校验的 DLL。
- R5. **缓存与并发**：复用现有 `vlc_runtime` 的发布/校验/身份锁语义；两个 Arke 同时下载同一包时
  只有一个真正落盘，另一个等待后复用；损坏缓存按现有规则保留证据并重建。
- R6. **首用体验**：无包时 Quick Look 不显示"此版本没有视频引擎"这类安装错误，而是
  "正在下载视频引擎（12.3 MB / 36.8 MB）"并提供取消；完成自动继续打开；
  失败给出本地化原因 + 重试。PDF 同理。
- R7. **手动兜底**：设置中新增能力包管理入口（或并入现有 About/引擎区块），可查看已安装版本、
  检查更新、重新下载、以及**从文件导入离线包**（同一 zip 格式，同一套校验）。
- R8. **离线/内网**：支持导入离线包；无网络且无包时预览降级为明确提示 + "导入离线包"入口，
  不重试风暴、不阻塞其他文件操作。
- R9. **更新联动**：Arke 升级后若包版本变化，旧包可保留但不得被新 EXE 使用（沿用现有
  manifest 身份校验）；更新替换窗口内不启动下载发布，避免半新半旧。
- R10. **许可**：包内 notices 随包分发；`THIRD_PARTY_NOTICES.md` 与 About › Licenses 的说明
  改为"下载后随包提供"，FAAD/GPL 证据与相应源码提供方式保持可见。
- R11. **架构**：x64 与 ARM64 各自独立包；R2 对象键含 arch，客户端只取自己的架构。
- R12. **可观测**：下载/校验/发布各阶段写 log（大小、耗时、结果、错误类别），不记录用户媒体路径。
- R13. **测试**：下载状态机（续传、取消、校验失败、404、并发同包）、缓存复用、无包降级、
  导入离线包、更新窗口内不发布；现有 `vlc_runtime` / `pdf_runtime` 测试不回归。
- R14. **变更记录**：`.changeset/` 一条 minor（英文 + zh-TW + zh-CN）。
- R15. **发布产物**：`cargo xtask build` 在 `dist/` 下按上传键路径产出能力包
  （`dist/packs/<id>/<slot>/<arch>/payload.zip` + `.sha256` + `catalog-<arch>.json`）；
  新增 `cargo xtask packs-publish [--dry-run]` 用本机 `cf` CLI 上传到桶 `xarke`，
  键与 dist 下的相对路径一致。默认分发域 `https://xarke.180402.xyz`，
  `ARKE_PACKS_BASE_URL` 可覆盖；`xarke.370888.xyz` 留作备用镜像。

## Acceptance Criteria

- [ ] 默认发行构建的 `arke.exe` 不再包含两份载荷（体积回落到约 57 MB），安装包明显变小（实测记录）。
- [ ] 干净配置 + 联网：空格打开视频 → 卡片内显示下载进度 → 下载校验完成后自动开始播放；
      PDF 首次预览同理。
- [ ] 断网且无包：给出可读提示与"导入离线包"入口；导入后立即可预览。
- [ ] 下载中断、R2 404、包被篡改：均给出分类明确的错误；被篡改/损坏的包不会被加载。
- [ ] 两个 Arke 同时首次使用：只发生一次有效发布，两个进程都能播放。
- [ ] 更新替换窗口内不会启动新的 host 或发布半成品包。
- [ ] 设置中的能力包入口可查看版本、重新下载、导入离线包。
- [ ] `dist/packs/` 下的四个 `payload.zip` 可由 `cargo xtask packs-publish` 上传到 `xarke`，
      公网 `https://xarke.180402.xyz/packs/...` 可下载且支持 Range。
- [ ] `cargo fmt` / `cargo lint` 干净；相关测试全绿；changeset 与第三方声明就位。

## Non-Goals（本期不做）

- 通用第三方插件 ABI / 插件市场 / 权限沙箱。
- 把 CAD、OCR、压缩等其它能力接入同一套包系统（架构上留接口，不在本期实现）。
- 改造更新器本身的分发源（更新仍走 GitHub Releases；R2 只承载能力包）。
- Linux / macOS 版本。
- CI（GitHub Actions）里的自动上传；本期用本机 `cf` CLI 的 `packs-publish`。

## 已确认的产品决策

1. 分发方式：**自动为主 + 手动兜底**——首次预览自动下载，失败或离线时可在设置里手动下载/导入。
2. 范围：**只外置 VLC + PDFium**；架构上留能力包接口，但不做通用第三方插件系统。
3. 离线形态：**lite 单变体 + 离线包导入**，不同时维护内嵌载荷的 full 安装包。

## Deferred（不阻塞实现）

- 发布自动化（GitHub Actions）里接 R2 上传：本期先在本地用 `cf` CLI 跑 `packs-publish`。
- `xarke.370888.xyz` 作为备用镜像的客户端切换逻辑（先只记录域名）。
