# 实施计划：更新下载的 R2 官方镜像

> 提交前需人工审查 `prd.md` / `design.md` / 本文件；`task.py start` 之后才动代码。

## 0. 前置

- 工作区：`C:\Users\14244\Desktop\Code\Arke`
- 工具：`C:\Users\14244\.cargo\bin\cargo.exe`、`C:\Program Files\Git\cmd\git.exe`（均不在 PATH）
- 当前版本 `0.43.4`；`dist/` 已有 `xarke-0.43.4` 与 legacy `arke-0.43.4` 产物

## 1. 客户端：镜像模块

- [x] 新建 `crates/app/src/update_mirror.rs`
  - `Mirror { exe_url, sig_url, sha_url }`、`Mirror::for_version` / `Mirror::at`（去 base 尾 `/`）
  - `Stop { Caller, Failed(String) }`
  - `download(release, mirror, part, progress)`：`get_resumed_via` + 调用方进度 + 慢速/大小判定 +
    `.minisig`/`.sha256` 校验 + 读回 bytes
  - 慢速纯函数 `too_slow(elapsed, bytes)`：15 s 预热、32 KB/s 下限
  - 测试：URL 生成（含无 sha、base 尾斜杠）、慢速判定
- [x] `crates/app/src/main.rs` 增加 `mod update_mirror;`（按现有 mod 顺序放 update_* 附近）

## 2. 构建开关

- [x] `crates/app/build.rs`：新增 `ARKE_RELEASES_MIRROR`（默认空），写入 `rustc-env`；模块文档补一行
- [x] `crates/app/src/build_info.rs`：`RELEASES_MIRROR` 常量
- [x] `tools/xtask/src/main.rs::cmd_build`：`.env("ARKE_RELEASES_MIRROR", releases_mirror())`；
      默认 `https://xarke.180402.xyz/releases`，同名环境变量可覆盖

## 3. 客户端：Release 与下载编排

- [x] `crates/app/src/update.rs`
  - `Release` 增加 `mirror: Option<update_mirror::Mirror>`；两个 `Release {}` 字面量（生产 + 测试）补齐
  - `pick_for` 拆 `pick_for_at(..., mirror_base)`；生产包装传 `build_info::RELEASES_MIRROR`
  - `pick_from_feed_for` 同样构造镜像
  - `download_to`：先镜像；`Caller` → `HttpError::Stopped`；`Failed` → info 日志 + 删 `.part` + 现有 GitHub 流程
  - 抽出 GitHub 下载/验签/哈希为独立函数，保持现有“线路→直连、签名失败重试”行为不变
  - 测试：`pick_for_at` 带样例 base 断言三个镜像 URL；base 空 → `None`
- [x] 更新 `update_route.rs` 模块注释：镜像优先、线路只作用于 GitHub 地址（行为不变）

## 4. 发布工具

- [x] `tools/xtask/src/main.rs`
  - `cmd_mirror(args)`：`<version>`、`--bucket`（默认 `xarke`）、`--dry-run`
  - `--from-github`：HEAD 解析该版本全部候选资产的签名三件套，下载到 `dist/mirror-v<version>/`，
    逐个 exe 按 `.sha256` 校验后上传（CI 发布后本地没有 `.minisig` 的路径）
  - 扫描 `dist/`：`xarke-`/`arke-` + `<version>` + 边界 `.`/`-`；只收 `.exe/.sha256/.minisig`；
    每个 exe 必须有 `.sha256` 与 `.minisig`，否则报错
  - key `releases/v<version>/<name>`；MIME exe/octet-stream、其余 text/plain；`cmd /C cf r2 objects put ...`
  - dispatch + usage 行 + `//!` 列表
  - `cmd_publish` 末尾打印 `next: cargo xtask mirror <version> --from-github`
  - 测试：版本文件名过滤（含 `0.43.40` 排除、legacy、setup/arm64）、key/MIME
- [x] `CONTRIBUTING.md` 发布步骤：publish 后补 `cargo xtask mirror <version> --from-github`

## 5. 变更记录

- [x] `.changeset/update-r2-mirror.md`：`default: patch`，英文 + zh-TW + zh-CN
- [x] `.trellis/spec/arke-app/backend/update-download.md`（新）：更新下载的源顺序、镜像信任、镜像命令；
      `index.md` 增加一行
- [x] 若实现与设计有偏差，先回写 `design.md`（`--from-github` 路径与 dry-run 存在性检查已补写）

## 6. 验证

按顺序执行（PowerShell，先设置 `$cargo`）：

```powershell
$cargo = "$env:USERPROFILE\.cargo\bin\cargo.exe"
& $cargo fmt --check
& $cargo check -p arke-app
& $cargo nextest run -p arke-app -- update
& $cargo nextest run -p xtask
& $cargo xtask mirror 0.43.4 --dry-run
```

- [x] 单测全绿；`--dry-run` 打印 `releases/v0.43.4/...`，不调用 `cf`
- [ ] `cargo lint`（可选）：仓库既有 clippy 基线在 `--all-targets` 下报 155 个 error（`print_stderr` 等），
      不能作为门禁；已单独过滤，`update.rs` / `update_mirror.rs` 无告警
- [ ] 手动（有网时）：把 `dist` 的一个 `.sha256` 上传到测试 key 后，用临时 `#[ignore]` 下载验证 206/签名；
      或至少用 `WinHTTP`/浏览器确认 `https://xarke.180402.xyz/releases/v0.43.4/...` 在发布后返回 200/206

## 6.1 验证结果（2026-12-14）

| 命令 | 结果 |
| --- | --- |
| `cargo fmt --check` | 通过 |
| `cargo check -p arke-app` | 通过；仅 `settings.rs` 既有 `dead_code` 警告 |
| `cargo nextest run -p arke-app -- update` | 56/56 通过（含镜像 URL、慢速判定、回退编排） |
| `cargo nextest run -p xtask` | 28/28 通过（含资产过滤、key、8 个候选、`expected_sha`） |
| `cargo xtask mirror 0.43.4 --dry-run` | 本地 `dist/`：列出 8 个对象键；警告缺 `.minisig`（本地未签，符合预期） |
| `cargo xtask mirror 0.43.4 --from-github --dry-run` | 通过：24 个键（8 个 exe × exe/sha/sig），确认 v0.43.4 的 8 个资产均带 `.sha256`/`.minisig`；GitHub 资产 CDN 偶发 TLS 35，已给 HEAD/下载加 3 次重试 |
| `cargo xtask mirror 0.43.4`（本地无 `.minisig`） | 按预期以明确错误退出，未调用 `cf` |
| `cargo xtask status` | 识别 changeset：0.43.5，三语无缺失 |

未完成（需环境/权限）：`cf` 不在本机，未真正上传任何对象；“只走镜像”“404/慢速回退”未做端到端联网验证，
逻辑由单测与 `--from-github --dry-run` 的 24 个 200 结果覆盖。GitHub 直连在本机时通时断（TLS 35），
`--from-github` 的 HEAD/下载已重试 3 次；发布者仍建议在可用代理环境跑（`curl` 认 `HTTPS_PROXY`）。

## 7. 回滚点

- 客户端改动独立：回退 `update_mirror.rs` + `Release.mirror` + `download_to` 的镜像分支即可恢复原状；
  镜像对象留在 R2 不影响旧客户端。
- `xtask mirror` 只上传，不删对象；回滚不需要清理 R2。

## 8. 提交

- Phase 3.4：按工作流先给提交计划（工作提交 → 归档/日志提交），人工确认后执行；不 amend、不 push。
