# 更新下载多路分段并行与速度/ETA

## Goal

把更新下载从“单连接、只能看进度条”改成 **4–8 路 Range 分段并行**，并在 Settings > About 显示
**实时速度与剩余时间**。单连接保留为回退路径：服务器不支持 Range、分段失败或用户停止时都有明确行为。

## Background

P0（`12-14-update-r2-mirror`）已让更新先走项目自有的 R2 镜像。速度仍受单连接限制，2026-12-14 实测：

| 场景 | 结果 |
| --- | --- |
| GitHub 直连（WinHTTP） | 12002 超时 / 12152，不可用 |
| GitHub 经系统代理，单连接 | 241–301 KB/s |
| GitHub 经系统代理，4 路 | 536 KB/s（2.2×） |
| GitHub 经系统代理，8 路 | 1.06 MB/s（4.4×） |
| R2 直连，单连接 | 236–540 KB/s，支持 `Range`（206） |

便携版裸 exe 57.3 MB，安装版 setup 15.7 MB。单连接 250 KB/s 下 57.3 MB 约 3.8 分钟；8 路约 55 秒。
现在的 UI 只有 `Downloading 0.43.5: 12.3 / 57.3 MB`，看不出“在动还是卡死”，用户只能干等。

## Requirements

- R1. **分段并行**：对同一 URL 发 N 个 `Range: bytes=a-b` 请求，各自写入 `.part` 的对应偏移；
  N 按大小决定（≥16 MB 用 8，8–16 MB 用 4，4–8 MB 用 2，<4 MB 用 1），每段不小于 2 MB。上限 8，不随 CPU 核数放大。
- R2. **能力探测**：先发一个 1 字节的 `Range` 探测。返回 206 且 `Content-Range` 总长与 `release.size` 一致才并行；
  返回 200（忽略 Range）或长度不符时退回现有单连接路径，不报错、不重试。
- R3. **续传**：并行进度记在 `.part.map`（每行 `start-end`），重启后只补未完成的段；文件预分配为总长，
  写完的段不重下。`.part.map` 与 `.part` 同生命周期：换版本、成功安装、回退 GitHub 前都删除。
- R4. **完整性**：并行拼装后仍由现有 `.minisig` + `.sha256` 校验；校验失败时删除 `.part`/`.part.map`
  并整份重下一次，再失败才走 GitHub 回退。任何一段出错即停掉其余段，带上首个错误原因。
- R5. **速度与 ETA**：下载器每 100 ms 汇总一次进度，用 2 s 平滑窗口算速度；UI 文本
  `Downloading %{version}: %{got} / %{total} MB · %{speed} · %{eta}`，速度 `1.2 MB/s` / `821 KB/s`
  （<1 MB/s 用 KB/s），ETA 为 `m:ss`（未知时省略该段，退回现有 `update.downloading`）。
  新增 key 需 7 种语言齐全（en / zh-TW / zh-CN / de / es / pt-BR / ja），占位符一致。
- R6. **停止**：用户取消（或自动更新被关掉）时置停止标志，所有段在下一个 64 KB 块返回，
  不写半截数据、不留后台线程；`Stop::Caller` 语义不变，不触发回退。
- R7. **不劣化**：小文件（<4 MB，如 setup 15.7 MB 走 4 路）与无 Range 的服务器、代理异常、
  单段失败都要能落到单连接；镜像与 GitHub 两条线路都适用，下载线路（`update_route.rs`）语义不变。

## Acceptance Criteria

- [x] `segments(total, n)` 覆盖 `[0, total)`，无空洞无重叠；`parts_for(size)` 在 16 MB / 4 MB 边界取值正确。
- [x] 探测返回 200 时不做并行，直接走单连接；206 但总长与 `release.size` 不符时同样退回单连接（不拼接）。
- [x] 并行写入乱序完成时文件内容与按序拼接一致（单测用临时文件 + 假段写入）。
- [x] 中断后 `.part.map` 只保留已完成段，重启只请求剩余段（单测可直接调用分段计划函数）。
- [x] 签名/哈希失败会删除 `.part` 与 `.part.map` 并整份重试一次，仍失败才回退 GitHub。
- [x] 用户停止后 1 s 内所有段退出，返回 `Stopped`，不产生 GitHub 请求。
- [x] About 页显示 `12.3 / 57.3 MB · 1.1 MB/s · 0:41`；速度未知时不显示速度和 ETA，文案与现在一致。
- [x] `cargo nextest run -p arke-app -- update`、`-p xtask` 通过；`cargo fmt --check` 通过；
      `cargo xtask i18n` 无缺失 key。
- [x] 实测对比记录在 `implement.md`：同一网络同一文件，1 路 vs 8 路耗时。

## Non-goals

- 更新检查（`api.github.com` / `releases.atom`）的并行或镜像化。
- 便携版打包成压缩包（57.3 MB → ~16 MB，单独任务）。
- 断点续传跨版本或跨源共享（镜像与 GitHub 字节相同，但仍按“换源即重来”处理）。
- 为能力包（PDF/VLC 引擎）下载复用并行实现；它们各 36 MB 级，后续可评估。

## Constraints

- 只用 WinHTTP（`arke_remote::http`），不引入新 TLS 栈；`Session` 已是 `Send + Sync`，每段自建 `Exchange`。
- 文件写入用 `std::os::windows::fs::FileExt::write_at`，每段独立句柄，避免共享游标。
- 所有用户可见文案走 `crates/app/locales/app.yml`，7 语言同改。
- 不改安装/替换/静默更新状态机，只改下载实现与状态里的进度形状。

## Risks

- 对同一主机开 8 条连接：更新器常见做法，但要限制在 8 条、只在下载期间存在、首错即停。
- 代理或企业网关把 Range 拆包：探测能识别 200，退回单连接；分段请求中途出错则整份重试一次。
- 速度抖动：2 s 平滑 + 100 ms 采样，避免数字乱跳；<1 s 的采样不出速度。
- `.part.map` 与 `.part` 不一致（磁盘写失败）：校验兜底，失败即整份重下，不会安装坏文件。
- 4 路在 R2 上可能不如 8 路明显（R2 单连接已 236–540 KB/s）：按大小分档，小文件不强行并行。