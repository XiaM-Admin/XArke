# 更新下载走 R2 官方镜像并回退 GitHub

## Goal

把更新资产同时发布到项目自己的 Cloudflare R2（`xarke.180402.xyz/releases`），客户端下载更新时先走镜像，
镜像失败或明显过慢时回退现有的 GitHub/下载线路流程。签名与 SHA-256 校验不变，镜像只被当作一个不信任的存储。

## Background

2026-12-14 实测（本机，WinHTTP 与应用同路径）：

| 路径 | 结果 |
| --- | --- |
| GitHub 直连 | 12002 / 12152，基本不可用；普通客户端单连接约 13 KB/s |
| GitHub 经系统代理（单连接） | 241–301 KB/s |
| 项目 R2 直连 | 236–540 KB/s，支持 Range（206） |
| 能力包 R2 分发历史记录 | 36.8 MB / 11.2 s ≈ 3.3 MB/s |

当前 `update.rs::download_to` 只从 GitHub 下载，`Release.exe_url` 指向 `github.com/.../releases/download/...`；
国内用户不配代理时更新不可用或极慢。能力包已经走 R2（`packs.rs` + `cargo xtask packs-publish`），
更新资产复用同一套分发设施是成本最低的修复。

## Requirements

- R1. 发布侧：新增 `cargo xtask mirror <version> [--from-github] [--bucket <name>] [--dry-run]`，把该版本的
  全部更新资产（`xarke-<version>*.exe`、对应 `.sha256`、`.minisig`，以及桥接版本的 `arke-*` 同名文件）
  上传到 R2 的 `releases/v<version>/<文件名>`；使用本机 `cf r2 objects put`，与 `packs-publish` 一致。
  `--from-github` 从已发布的 GitHub Release 下载签名资产（CI 发布后本地没有 `.minisig` 的路径）。
- R2. 客户端：`Release` 带上镜像 URL（exe / `.minisig` / `.sha256`），由 GitHub 资产名和版本推导：
  `<base>/v<version>/<asset 名>`；`<base>` 来自构建期 `ARKE_RELEASES_MIRROR`（`cargo xtask build` 默认设为
  `https://xarke.180402.xyz/releases`，为空表示只用 GitHub）。
- R3. 下载顺序：先镜像；镜像网络失败、404、大小不符、签名/哈希校验失败，或在 15 s 预热后持续低于 32 KB/s，
  则删除 `.part` 并回退到现有的“下载线路 → GitHub 直连”流程。用户主动取消必须直接停止，不能回退重下。
- R4. 校验不放松：无论来自哪个源，都必须通过 Arke 更新签名的校验（资产名 + 版本 + 字节）以及发布的 SHA-256；
  镜像提供的签名/哈希文件与 GitHub 的发布内容等效。
- R5. 可观测：镜像被使用、失败原因、回退动作写 `info`/`debug` 日志；不新增 UI 文案。
- R6. 兼容：开发构建（`cargo build`、测试）镜像为空，行为与现状一致；用户已配置的“下载线路”只作用于
  GitHub 地址，镜像请求仅沿用其 HTTP 代理（若配置的是代理），不会被镜像前缀污染。
- R7. 发布流程：`cargo xtask publish` 仍只发 GitHub，CI 不需要新增凭据；发布后补跑 `cargo xtask mirror <version>`，
  并在 `CONTRIBUTING.md` 写明。`cmd_publish` 结束时打印该提示。
- R8. 性能目标：能从 R2 访问、但 GitHub 直连失败或极慢的用户，更新从“失败 / 75 分钟级”恢复到
  2–4 分钟级（57.3 MB @ 0.25–0.54 MB/s）；不比现状更慢（镜像不可达时只多一次失败的请求）。

## Acceptance Criteria

- [x] `cargo xtask mirror 0.43.4 --dry-run` 列出 `releases/v0.43.4/...` 的对象键，不上传、不需要 `cf`。
- [x] `cargo xtask mirror 0.43.4` 在缺少 `.minisig` 或 `.sha256` 时以明确错误退出，不留下半套资产。
- [x] `Release` 从 API / feed 选出后带正确的镜像 URL；镜像 base 为空时字段为 `None`。
- [ ] 镜像可用时下载只走镜像；镜像不可用时依次尝试镜像、下载线路、GitHub 直连，最终结果与现状一致。
      *（代码与单测覆盖分支；本机无 `cf`、未上传对象，未做端到端联网演练。）*
- [ ] 镜像返回错误内容（错误页、旧版本、被篡改字节）时不会被安装；签名或哈希失败后回退 GitHub。
      *（签名/哈希失败即删 `.part` 并回退，由代码路径保证；未联网演练。）*
- [ ] 用户取消（自动更新的 stop）不会触发回退下载，直接结束。*（`Stop::Caller` 直接返回 `Stopped`；未加单测。）*
- [x] `cargo nextest run -p arke-app -- update`、`cargo nextest run -p xtask` 通过；`cargo fmt --check` 通过。
- [x] 变更集（中英三语）存在，`cargo xtask status` 无缺失翻译。

## Non-goals

- 多连接分段下载（单独任务，预计再提速 2–4×）。
- 便携版改为下载压缩包（体积 57.3 MB → ~16 MB）。
- 更新检查也走镜像（`latest.json` + 签名清单）；本期检查仍是 GitHub API / atom。
- CI 自动上传 R2（需要 Cloudflare 凭据）；本期在发布机上补跑命令。
- 旧的已发布版本补传镜像资产（当前运行的版本不认识镜像，补传无收益）。

## Constraints

- 镜像域名是项目自有分发，不是用户可选的“下载线路”；`update_route.rs` 的语义保持不变。
- R2 桶无凭据、无签名能力；信任只来自 exe 内置的 minisign 公钥与 GitHub 发布的 `.sha256`。
- 所有用户可见文案改动必须走 `locales/app.yml` 三语；本期不新增文案。
- 不改变安装/替换/静默更新状态机，只改变下载来源。

## Risks

- R2 在部分网络同样不可达：回退 GitHub，行为不劣于现状。
- 镜像对象未上传（404）：每次更新多一次 ~1 s 的失败请求，随后回退。
- 低速阈值误判：最多少一次镜像的机会，回退到 GitHub；阈值只在 15 s 后生效，短文件不受影响。
- 发布忘记补跑 `mirror`：镜像缺对象 → 客户端回退，功能不坏；`publish` 末尾打印提示。
