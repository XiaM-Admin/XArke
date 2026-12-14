# 新版本发布 SOP（作业指引）

适用：XArke（Windows x64 / ARM64，GitHub 仓库 `XiaM-Admin/XArke`）。
简版流程见 [CONTRIBUTING.md § Releases](../CONTRIBUTING.md#releases)；本文是可照抄执行、含插件打包与 R2 上传的完整作业指引。
所有发布动作都封装在 `cargo xtask` 里，实现见 `tools/xtask/src/main.rs`。

## 0. 流程总览

```
开发期记录 changeset
  → cargo xtask status                 预检版本与翻译
  → cargo xtask version                定版：Cargo.toml + Cargo.lock + 3 个 CHANGELOG
  → git commit "chore(release): X.Y.Z"
  → git push origin main
  → git tag -a vX.Y.Z -m "Xarke X.Y.Z" && git push origin vX.Y.Z
  → CI release.yml：测试 → x64/ARM64 构建（exe + 安装包 + 插件包）→ attest
                     → MINISIGN 签名 → 发布 GitHub Release
  → 本地 cargo xtask build             打包复核（dist/，含插件包）
  → cf 上传 R2：packs-publish（插件有变更时）+ mirror（每次，--from-github）
  → 验证：cf list / HTTP 206 / 旧版本升级
```

两条路径：

- **主路径（推荐）**：推 tag 触发 CI 构建、签名、发布 GitHub Release。签名密钥只存在于 GitHub secret。
- **备用**：完全本地 `cargo xtask publish`，需要本机 `GITHUB_TOKEN` 与 `MINISIGN_SECRET_KEY`（§10）。

注意：**CI 不会上传 R2**。插件包和更新镜像都由本地 `cf` CLI 上传。

---

## 1. 前置条件

### 1.1 每台发布机

| 项目 | 要求 | 本机现状 / 备注 |
| --- | --- | --- |
| Rust | `rust-toolchain.toml` 指定的 stable + VS Build Tools | 已具备 |
| cargo-about | `cargo install cargo-about --locked --features cli`；每次 build 都会重生成 `THIRD_PARTY_LICENSES.md` | 0.9.3 已装 |
| Inno Setup | ≥ 6.7.4（6.7.4 起才通过 RedirectionGuard，#406） | 装在 `C:\Program Files\Inno Setup 7`，见下 |
| Cloudflare `cf` CLI | 1.1.0+，已登录，可访问桶 `xarke` | 1.1.0 已装（npm 全局） |
| git | `origin` = `https://github.com/XiaM-Admin/XArke.git`，主分支 `main` | 已具备 |

**Inno Setup 查找顺序**（`tools/xtask/src/main.rs` 的 `iscc()`）：

1. 环境变量 `ISCC`；
2. `ProgramFiles(x86)` / `ProgramFiles` / `LOCALAPPDATA\Programs` 下的 `Inno Setup 6\ISCC.exe`。

本机装的是 Inno Setup 7，不在自动查找范围，**每次打包前必须设置**（Git Bash）：

```bash
export ISCC="C:/Program Files/Inno Setup 7/ISCC.exe"
```

PowerShell：

```powershell
$env:ISCC = 'C:\Program Files\Inno Setup 7\ISCC.exe'
```

### 1.2 机密（只用于签名，绝不入库）

| 机密 | 用途 |
| --- | --- |
| `MINISIGN_SECRET_KEY` | CI 仓库 secret，release/nightly 工作流读取；本地 publish 时作为环境变量。内容是**未加密**的 minisign 私钥文本（整份文件或单独的密钥行均可） |
| `GITHUB_TOKEN` | 仅本地 `cargo xtask publish` 需要，对 `XiaM-Admin/XArke` 有 write 权限 |
| minisign 密钥备份 | 只放密码管理器/离线安全位置；公钥已内置在 `crates/app/src/update_sig.rs` |

密钥自检（本地环境变量已设置时）：

```bash
cargo xtask sign-check   # 用私钥签探针并对照 Arke 内置公钥
```

### 1.3 仓库状态

- GitHub Actions 已启用。**fork 仓库会被 GitHub 自动禁用 Actions**，需到 Actions 页手动 re-enable。
- 工作区没有未提交的功能改动，避免混进版本提交。

---

## 2. 步骤一：定义版本升级

### 2.1 开发期记录 changeset

每个用户可见变更一个 changeset（英文 + 繁体 + 简体，三语缺一不可）：

```bash
cargo xtask change minor "Tabs can be reordered by dragging" \
  --zh-TW "分頁可以拖曳排序" --zh-CN "标签页可以拖动排序"
```

- 级别：`patch` = 修复，`minor` = 功能，`major` = 破坏性变更。
- 0.x 规则：`major` 等同 `minor`（`0.4.3` → `0.5.0`），与 Cargo 一致。
- 文件落在 `.changeset/*.md`，格式同 changesets/knope，见 `.changeset/README.md`。

### 2.2 发布前预检

```bash
cargo xtask status
```

输出：当前版本、按 changesets 推导的下一版本、changeset 列表、缺失翻译清单。有缺翻译时先补齐再继续。

### 2.3 执行定版

```bash
cargo xtask version
```

必须核对 `git diff`，应且只应包含：

| 文件 | 变化 |
| --- | --- |
| `Cargo.toml` | `[workspace.package] version` 从旧值改为 `X.Y.Z` |
| `Cargo.lock` | 各工作区成员版本随之刷新（由 cargo 调用自动更新） |
| `CHANGELOG.md` | 顶部新增 `## X.Y.Z (YYYY-MM-DD)` 英文段落 |
| `CHANGELOG.zh-TW.md` | 同上（繁体） |
| `CHANGELOG.zh-CN.md` | 同上（简体） |

同时会删除本次消费的 `.changeset/*.md`，并打印 `next: git commit, git tag vX.Y.Z, cargo xtask publish stable`。

注意：

- 没有任何 changeset 时 `version` 会拒绝执行；stable 构建要求 changesets 已清空。
- 依赖有变动时，建议在版本提交里一并刷新许可清单：

  ```bash
  cargo xtask licenses
  git add THIRD_PARTY_LICENSES.md
  ```

  （`cargo xtask build` 也会自动重生成并复制到 `dist/`，但提前生成可避免 tag 构建时出现未提交差异。）

---

## 3. 步骤二：提交

只提交发布相关文件，不混功能改动：

```bash
git status
git add Cargo.toml Cargo.lock CHANGELOG.md CHANGELOG.zh-TW.md CHANGELOG.zh-CN.md
# 依赖有变化时：git add THIRD_PARTY_LICENSES.md
git commit -m "chore(release): X.Y.Z"
```

历史参照：`d416e4c2 chore(release): 0.43.4`，正好 5 个文件（3 个 CHANGELOG + Cargo.toml + Cargo.lock）。

可选本地把关（CI 也会跑；全量较慢）：

```bash
cargo nextest run --locked --workspace --profile ci
```

---

## 4. 步骤三：推送 main

```bash
git push origin main
```

- 推送会触发 `release-cache.yml`（`Cargo.toml`/`Cargo.lock` 变化时预热 release 依赖缓存，异步执行，不阻塞后面的 tag 构建）。
- 确认远端 main 与本地一致后再打 tag。

---

## 5. 步骤四：打 tag 并触发 CI 发布

### 5.1 创建并推送 tag

当前约定为**附注 tag**（v0.43.4 起），消息 `Xarke X.Y.Z`：

```bash
git tag -a vX.Y.Z -m "Xarke X.Y.Z"
git push origin vX.Y.Z
```

- tag 必须等于 `cargo xtask release-version stable` 的输出（即 `Cargo.toml` 版本）；CI 第一步 `release-tag.sh` 强校验，不一致直接失败。
- 轻量 tag 也能触发（v0.43.3 及更早是轻量 tag），但 `git push --follow-tags` **不会推送轻量 tag**——要么用附注 tag，要么显式 `git push origin vX.Y.Z`。
- RC 版本 tag 形如 `vX.Y.Z-rc.N`，见附录 A。

### 5.2 CI（release.yml）自动做什么

触发条件：推送 `v*` tag。

1. **test job**（只读 token）：校验 tag 与版本一致 → `cargo nextest run --locked --workspace --profile ci`。
2. **build job × 2**（x64 / ARM64 并行，只读 token）：
   - 安装固定版本、固定 SHA-256 的 Inno Setup 6.7.4，设置 `ISCC`；
   - `ARKE_REQUIRE_SETUP=1` 强制安装包必须产出；
   - `cargo xtask build <channel> --arch <arch> --legacy-assets`（RC 另带 `--number N`）；
   - x64 跑 exe 体积预算检查（只警告，不失败，见 `.github/perf/exe-size-budget`）。
3. **publish job**（唯一有写权限的 job）：
   - `actions/attest` 为 `dist/*.exe` 生成构建来源证明；
   - `cargo xtask publish <channel> --prebuilt --legacy-assets`：
     - 用 `MINISIGN_SECRET_KEY` 给每个 exe/安装包与 notes/changelog 生成 `.minisig`；
     - 创建 GitHub Release `vX.Y.Z`（RC/nightly 标记 prerelease）；
     - 上传 exe、安装包、`.sha256`、`.minisig`、三语 notes/changelog、`THIRD_PARTY_LICENSES.md`。

4. **release-notice.yml**：发布成功后，自动到 notes 中 `(#N)` 引用的 issue 下留言；stable 还会关闭这些 issue。旧 tag 可手动 dispatch 指定 tag 重发通知。

### 5.3 资产清单（0.43.x 桥接期）

CI 目前带 `--legacy-assets`（0.43 改名桥接），同一个文件会以 `xarke-*` 和 `arke-*` 两个名字发布：

| 资产 | 数量 |
| --- | --- |
| `xarke-X.Y.Z.exe`、`xarke-X.Y.Z-arm64.exe`、`xarke-X.Y.Z-setup.exe`、`xarke-X.Y.Z-arm64-setup.exe` + `arke-*` 同名单 | 4 + 4 |
| 以上每个的 `.sha256` / `.minisig` | 每个 exe 2 个 |
| `xarke-X.Y.Z-notes.md`、`xarke-X.Y.Z-changelog.zh-TW.md`、`xarke-X.Y.Z-changelog.zh-CN.md`（含 `arke-*` 别名，各带 `.minisig`） | 6 + 6 |
| `THIRD_PARTY_LICENSES.md`（不签名） | 1 |

0.43 系列结束后可移除 workflow 里的 `--legacy-assets`（注释里已写明）。

### 5.4 观察与确认

- Actions › release：确认 test / build × 2 / publish 全绿。
- Releases 页：资产齐全、三语 notes 正确、stable 不是 prerelease。
- 可选：验证构建来源证明

  ```bash
  gh attestation verify xarke-X.Y.Z.exe -R XiaM-Admin/XArke
  ```

---

## 6. 步骤五：本地打包（含插件与安装包）

用途：安装/升级自检、离线产物、为 R2 插件上传生成 `dist/packs/`。CI 已独立构建并发布，本地同版本构建只用于复核。
时间点：`cargo xtask version` 之后任意时刻（stable 构建要求 changesets 已清空）。

### 6.1 命令

```bash
export ISCC="C:/Program Files/Inno Setup 7/ISCC.exe"   # 打安装包必需
cargo xtask build stable                # 默认 x64 + ARM64
cargo xtask build stable --arch x64     # 日常只打 x64（ARM64 交给 CI）
```

- 未设置 `ISCC` 时 build 仍会产出 exe 和插件包，只是跳过安装包（打印 `Inno Setup not found: no installer`）。
- 本机缺 MSVC ARM64 构建工具时不要跑默认双架构，用 `--arch x64`。
- 想让缺失安装包直接报错：`ARKE_REQUIRE_SETUP=1 cargo xtask build stable`。
- 需要模拟 CI 的桥接资产：追加 `--legacy-assets`（本地一般不需要）。

### 6.2 产物（`dist/`，已被 .gitignore 忽略）

| 文件 | 说明 |
| --- | --- |
| `xarke-X.Y.Z.exe` / `xarke-X.Y.Z-arm64.exe` | 主程序；嵌入版本、通道、commit、发布仓库、镜像基址 |
| `xarke-X.Y.Z[-arm64]-setup.exe` | Inno Setup 安装包（需要 `ISCC`） |
| 同名 `.sha256` | 每个 exe/安装包一个，更新校验用 |
| `xarke-X.Y.Z.md` | 英文 release notes |
| `THIRD_PARTY_LICENSES.md` | cargo-about 重新生成并复制 |
| `packs/` | 插件（能力包）目录，见 6.3 |

要点：

- 本地 `build` **不生成 `.minisig`**；签名只发生在 `publish`（CI 或本地 publish）。
- `dist/` 不做清理，历史版本文件会保留；`mirror` / `publish` 都按版本文件名过滤，不会误传。
- 安装自检：用 `setup.exe` 覆盖安装旧版本，确认升级、卸载、关联正常。
- GUI 冒烟：若同时运行已安装实例和 `dist` 实例，用 `--ppid-relaunched --no-resident` 启动，绕过单实例管道（否则会转交给旧引擎）。

### 6.3 插件（能力包）打包细节

插件 = 两个按需下载的能力包 + 嵌入 exe 的 catalog：

| 能力包 | 源文件（git 跟踪） | 内容 |
| --- | --- | --- |
| `vlc` | `crates/app/assets/vlc/<arch>/payload.zip` | VLC 运行时（含 `plugins/`，约 35 MB） |
| `pdfium` | `crates/app/assets/pdfium/<arch>/payload.zip` | PDFium 渲染 DLL（约 4 MB） |

构建时发生的事：

1. `cargo xtask packs --arch <arch>` 读取两个 `payload.zip` 的 `manifest.json`，写 `crates/app/assets/packs/<arch>/catalog.json`（catalog 嵌入 exe，包含下载 URL、大小、SHA-256）。
2. `stage_packs` 把它们按 R2 键布局复制进 `dist/`：

   ```
   dist/packs/vlc/<slot>/<arch>/payload.zip        (+ .sha256)
   dist/packs/pdfium/<slot>/<arch>/payload.zip     (+ .sha256)
   dist/packs/catalog-<arch>.json
   ```

插件内容需要更新时：

- **VLC**：从已人工校验来源的 VLC 运行时目录重新生成 payload（不联网下载）：

  ```bash
  cargo xtask vlc-payload --runtime <解包的 VLC 目录> [--arch x64|arm64] [--version <libvlc 版本>]
  ```

  输入目录必须含 `libvlc.dll`、`libvlccore.dll`、`COPYING.txt` 和 `plugins/`；会校验 PE 架构并核对哈希。
- **PDFium**：没有 xtask 再生成命令，`payload.zip` 是固定产物（构建来源与哈希见 `THIRD_PARTY_NOTICES.md`）；更新时替换 zip，再 `cargo xtask build` 刷新 catalog。

注意：插件包上传需要 `dist/packs/` 里同时有 x64 与 arm64 文件。若本机只 build 了 x64，可下载 CI 的 `dist-arm64` 产物补齐，或临时准备 ARM64 工具链跑双架构 build。

---

## 7. 步骤六：上传 R2（Cloudflare `cf` CLI）

### 7.1 桶、域名与键约定

| 项目 | 值 |
| --- | --- |
| 桶 | `xarke` |
| 公开主域 | `https://xarke.180402.xyz`（构建内置的默认基址） |
| 备用域 | `https://xarke.370888.xyz`（同为 enabled） |
| 更新镜像基址 | `https://xarke.180402.xyz/releases`（构建期常量，可用 `ARKE_RELEASES_MIRROR` 覆盖） |
| 更新资产键 | `releases/v<version>/<文件名>` |
| 插件包键 | `packs/<id>/<slot>/<arch>/payload.zip`、`packs/catalog-<arch>.json` |

`cf` 由 xtask 以 `cmd /C cf r2 objects put ...` 调用，要求 `cf` 在 Windows PATH 且已登录。先做一次连通检查：

```bash
cf --version
cf r2 objects list --bucket-name xarke
```

### 7.2 插件包上传（内容有变更才需要）

时机：最好在定版后、推 tag 前完成（此时本地 build 已生成 `dist/packs/`）；至少要保证新版本用户首次使用视频/PDF 前对象已就绪。先传插件包再发新版 EXE 是安全的——旧版 EXE 只认旧 catalog，提前上传新包无副作用。

```bash
cargo xtask packs-publish --dry-run     # 只打印 cf 命令，不上传
cargo xtask packs-publish               # 上传 dist/packs 下全部文件
```

- 默认桶 `xarke`，可 `--bucket <name>` 覆盖。
- 上传 `dist/packs/**` 共 10 个对象（双架构时）：4 个 `payload.zip` + 4 个 `.sha256` + 2 个 catalog（每架构 5 个：2 个 payload + 2 个 sha + 1 个 catalog）。
- 键 = `packs/` + 相对 `dist/packs/` 的路径；MIME：zip → `application/zip`，json → `application/json`，其余 → `text/plain`。
- 改动插件后才需要重传；未变更时对象仍在桶里，无需重复上传。

### 7.3 更新资产镜像（每次发布必做）

CI 发布完成后，本地没有 `.minisig`，必须用 `--from-github`：从已发布的 GitHub Release 拉取签名资产、逐个 exe 校验 `.sha256`，再上传。

```bash
cargo xtask mirror X.Y.Z --from-github --dry-run   # 预演：HEAD 探测 + 打印 cf 命令
cargo xtask mirror X.Y.Z --from-github             # 下载 → 校验 → 上传
```

- 键：`releases/vX.Y.Z/<文件名>`；MIME：exe → `application/octet-stream`，其余 → `text/plain`。
- 每个 exe 必须同时存在 `.sha256` 与 `.minisig`，否则报错退出（避免半个镜像）。
- 0.43.x 桥接期参考：8 个 exe（`xarke-*` + `arke-*` 别名）× 3 个文件 = **24 个对象**；移除 legacy 后为 12 个。
- 下载缓存目录：`dist/mirror-vX.Y.Z/`。
- 镜像对象未就绪时，客户端会自动回退 GitHub；上传失败不阻塞发版，但应尽快补传。
- `--from-github` 用 `curl.exe`，通过代理访问 GitHub 时可用 `HTTPS_PROXY`。
- 本地做过 `cargo xtask publish` 的情况（dist 里已有 `.minisig`）：直接 `cargo xtask mirror X.Y.Z`（不带 `--from-github`）。

### 7.4 上传后校验

```bash
# 对象存在
cf r2 objects list --bucket-name xarke

# 公开域可读 + Range 支持（期望 206）；PowerShell 里用 curl.exe，避免别名
curl.exe -sS -o NUL -w "%{http_code}\n" -r 0-3 https://xarke.180402.xyz/releases/vX.Y.Z/xarke-X.Y.Z.exe
curl.exe -sS -o NUL -w "%{http_code}\n" -r 0-3 https://xarke.180402.xyz/packs/vlc/<slot>/x64/payload.zip
```

最后用旧版本安装实例执行“检查更新”，确认实际走镜像、签名校验通过、能安装成功。

---

## 8. 步骤七：发布后检查清单

- [ ] GitHub Release `vX.Y.Z` 存在；stable 不是 prerelease；资产数量与 §5.3 一致
- [ ] 三语 notes/changelog 内容正确
- [ ] `dist/` 本地打包成功（exe + setup + `.sha256` + notes + 许可清单 + `packs/`）
- [ ] 插件有变更时：`packs-publish` 已上传，catalog 内 `archive_sha256` 与桶内对象一致
- [ ] `mirror --from-github` 已上传；`cf list` 能看到 `releases/vX.Y.Z/` 全部对象
- [ ] 公开域 206 探测通过（主域；备用域可选）
- [ ] 旧版本 → 新版本自动更新成功（镜像优先、签名校验）
- [ ] What's new / 关于页显示的版本与 commit 正确
- [ ] release-notice 已在相关 issue 留言（stable 已关闭）
- [ ] （可选）`gh attestation verify <exe> -R XiaM-Admin/XArke`

---

## 9. 故障处理

| 现象 | 处理 |
| --- | --- |
| CI 报 tag 与版本不一致 | `release-tag.sh` 用 `cargo xtask release-version stable` 对照 tag。确认 tag 指向含版本提交的 commit，且 `Cargo.toml` 版本正确；删本地/远端 tag 后重建 |
| CI 失败需要重跑 | 先在 Actions 页对该 run 点 “Re-run failed jobs”。若 publish 已半途创建 Release，或需要全新 run：<br>`gh release delete vX.Y.Z --yes`<br>`git push origin :refs/tags/vX.Y.Z`<br>`git tag -a vX.Y.Z -m "Xarke X.Y.Z"`<br>`git push origin vX.Y.Z` |
| Actions 整个被禁用 | fork 仓库会被 GitHub 自动禁用，去 Actions 页手动 re-enable；release.yml 没有 `workflow_dispatch` 入口，正式发布只能靠推 tag 触发（nightly 另有手动入口） |
| 签名密钥不匹配 | 本地：设置 `MINISIGN_SECRET_KEY` 后跑 `cargo xtask sign-check`，对照 `crates/app/src/update_sig.rs` 内置公钥；CI：检查仓库 secret |
| xtask 报 `running cf (Cloudflare CLI)` | `cf` 不在 PATH 或未登录；确认 `cmd /C cf --version` 可执行，并 `cf r2 objects list --bucket-name xarke` 验证登录 |
| 找不到 Inno Setup / 没有安装包 | xtask 只查 `ISCC` 与 `Inno Setup 6` 目录；本机 Inno Setup 7 必须设置 `ISCC`。CI 侧由 composite action 安装 6.7.4 |
| CI 报 `--locked` 失败 | `Cargo.lock` 未随版本提交；确认发布提交包含 lock 文件 |
| mirror 报缺 `.minisig` | CI 未完成签名发布，或误用了不带 `--from-github` 的本地模式；CI 路径请加 `--from-github`，本地路径先跑 `cargo xtask publish` |
| exe 体积预算超限 | 只是 warning，不阻塞发版；检查 `.github/perf/exe-size-budget` |
| 更新仍走 GitHub | 镜像对象缺失或 404（404 是确定答案，客户端不重试）；补跑 `mirror` 并校验 |
| 本地 dist 有旧版本文件 | 正常现象；`mirror`/`publish` 按版本文件名过滤，不会误传 |

---

## 10. 备用路径：完全本地发布（不使用 CI）

仅当 CI 不可用时使用；正常发布不要用（密钥不该离开 secret 管理）。

```bash
export GITHUB_TOKEN=...                                    # 对 XiaM-Admin/XArke 有 write
export MINISIGN_SECRET_KEY="$(cat /path/to/minisign.key)"  # 未加密私钥文本
export ISCC="C:/Program Files/Inno Setup 7/ISCC.exe"

cargo xtask sign-check          # 先验密钥
cargo xtask build stable        # 可选：先单独构建复核
cargo xtask publish stable      # 构建 + 签名 + 创建 Release 并上传
cargo xtask mirror X.Y.Z        # 用本地 dist（含 .minisig）上传 R2
cargo xtask packs-publish       # 插件包（如变更）
```

- 不带 `--legacy-assets` 时没有 `arke-*` 别名，与 CI 产物略有差异。
- 已由 CI 发布过的版本不要再跑本地 `publish`（Release 已存在会失败）。

---

## 附录 A：RC 与 nightly

| 通道 | 版本来源 | 触发方式 |
| --- | --- | --- |
| stable | `Cargo.toml` 版本（changesets 已清空） | 推 `vX.Y.Z` tag |
| rc | 下一 changeset 版本 + `-rc.N` | 推 `vX.Y.Z-rc.N` tag；N 自动取同名 rc tag 数 +1，或 `--number N` 指定 |
| nightly | 下一 changeset 版本 + `-nightly.YYYYMMDD` | Actions › nightly › Run workflow（手动；有 dry_run 选项） |

- 版本排序：`nightly < rc < stable`，自动更新的比较依赖该排序。
- rc/nightly 都标记为 prerelease；都不消耗 changesets（Cargo.toml 不动），稳定版发布仍要跑 `cargo xtask version`。
- nightly 的 dry-run 会先跑 `cargo xtask sign-check`，可在正式发布前暴露密钥问题。

## 附录 B：关键文件与速查

| 文件 | 作用 |
| --- | --- |
| `release.toml` | GitHub 发布仓库：`XiaM-Admin/XArke` |
| `tools/xtask/src/main.rs` | 所有发布命令实现（change/status/version/build/publish/mirror/packs-publish/sign-check） |
| `.github/workflows/release.yml` | tag 触发的测试 / 构建 / attest / 签名 / 发布 |
| `.github/workflows/release-cache.yml` | main 上预热 release 依赖缓存（每周一、四及依赖变更时） |
| `.github/workflows/release-notice.yml` | 发布后 issue 通知/关闭 |
| `.github/release-tag.sh` | tag 与版本一致性校验 |
| `.github/actions/install-inno-setup/action.yml` | CI 安装 Inno Setup 6.7.4（固定 SHA-256） |
| `installer/arke.iss` | 安装包脚本；版本/架构由 `/DAppVersion`、`/DArch` 传入 |
| `crates/app/src/update_sig.rs` | 内置更新公钥 |
| `crates/app/assets/{vlc,pdfium}/<arch>/payload.zip` | 插件包源文件（git 跟踪） |
| `crates/app/assets/packs/<arch>/catalog.json` | 插件目录（构建时重写并嵌入 exe） |
| `dist/` | 本地构建产物（git 忽略） |
