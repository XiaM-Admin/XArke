# 实施计划：更新下载多路分段并行与速度/ETA

> 提交前需人工审查 `prd.md` / `design.md` / 本文件；`task.py start` 之后才动代码。

## 0. 前置

- 工作区：`C:\Users\14244\Desktop\Code\Arke`；分支 `main`
- 工具：`C:\Users\14244\.cargo\bin\cargo.exe`、`C:\Program Files\Git\cmd\git.exe`（不在 PATH）
- 基线：P0 已合入（`9c62f65e`），镜像优先 + GitHub 回退可用

## 1. WinHTTP 能力

- [x] `crates/remote/src/http.rs`：`Exchange::content_range_total() -> Option<u64>`（`WinHttpQueryHeaders`
      取 `Content-Range`，解析 `/` 后总长；缺失或格式不对返回 `None`，不报错）
- [x] `crates/app/src/win_http.rs`：`RangeProbe { Ranged(Option<u64>), Whole }` + `probe_range(url, proxy)`
      （`Range: bytes=0-0`，206 取总长、200 即 `Whole`，正文不读）
- [x] `get_range_via(url, out, start, end, progress, proxy)`：发 `Range: bytes=<start>-<end>`，
      206 写入、200 返回 `HttpError::NoRange`（新变体）、其余状态照旧报错；正文超过请求长度即
      写错误（`InvalidData`）。分段用 `SegmentWriter` 包一层 `File`，每块 `FileExt::seek_write`
      写到绝对偏移，`get_range_via` 本身只认 `io::Write`
- [x] 单测：`content_range_total_of` 的解析（`"bytes 0-0/57313000"`、空格、`*`、空串）

## 2. 下载核心

- [x] 新文件 `crates/app/src/update_fetch.rs`
  - `Stop { Caller, Failed(String) }` 从 `update_mirror.rs` 移入（实现 `Display` 以适配
    `update_route::fetch` 的 `E: Display`）；`update_mirror` 与 `update.rs` 改引用
  - `parts_for(total)`（16 MB→8、8 MB→4、4 MB→2、其余 1）、`segments(total, parts)`、
    `PartMap`（`v1 <total>` + `start-end`，逐段追加）、`missing`、`discard`
  - `plan(url, size, proxy) -> Result<Plan, Stop>`：探测 206 且总长 == `size` → 并行；总长不符 →
    `Stop::Failed`（不拼接）；200 或探测失败 → 单连接
  - `download(url, size, part, progress, proxy) -> Result<(), Stop>`：并行失败（非 `Caller`）删
    `.part`/`.part.map` 后单连接重试一次
  - 并行：`thread::scope`，每段独立 `Exchange`；文件先 `set_len(total)`；`AtomicU64` 累计、
    `AtomicBool` 停止；主循环每 100 ms 回调一次并记录已完成段；首错停其余段、带回首个原因
  - `RateMeter`：2 s 窗口、<0.75 s 不给速率；`Download { done, total, rate }`
- [x] `crates/app/src/main.rs` 加 `mod update_fetch;`（`update_delivery` 之后）

## 3. 接入两条线路

- [x] `update_mirror.rs::download` 改为调用 `update_fetch::download`，`SlowWatch` 套在进度回调上
      （慢→返回 `false`→`Stop::Caller`→映射为 `Stop::Failed("too slow")`，仍走 GitHub 回退），
      镜像 `.minisig`/`.sha256` 校验不变
- [x] `update.rs`：`download` / `download_to` / `download_from_github` / `transfer` 的 `progress`
      改为 `FnMut(Download) -> bool`；`UpdateState::Downloading(Release, Download)`；
      `UpdateError::Download(String)`；`start_download` 的通道传 `Download`，初始状态
      `Download::at(0, release.size)`
- [x] `update_quiet.rs`（`Report::Progress(Download)`）、`tests_quiet_update.rs`、`tests_whats_new.rs`、
      `workspace_whats_new.rs`、`workspace_update.rs` 改匹配与构造
- [x] 清理规则：`download_to` 开头删旧 `.part`（`discard` 一并删 `.part.map`）；成功 rename 后删
      `.part.map`；签名/哈希失败、镜像失败回退 GitHub 前都 `discard`
- [x] `update.rs::download_to` 仍按“镜像 → 线路/GitHub”的顺序，`Stop::Caller` 一律不回退

## 4. 文案与格式

- [x] `crates/app/locales/app.yml` 新增 `update.downloading_speed`，7 语言：
      `Downloading %{version}: %{got} / %{total} MB · %{speed} · %{eta} left`
      （zh 用“剩 %{eta}”，其余语言各自的 left/noch/quedan/faltam/残り）
- [x] `workspace_update.rs`：`downloading_text(version, &Download)`；`format_speed`（≥1 MB/s 用
      `x.x MB/s`，否则 `NNN KB/s`）、`eta_of`（`m:ss` / `h:mm:ss`，无速率或超过一天省略）
- [x] 无速率时仍用 `update.downloading`（逐字不变）

## 5. 变更记录与文档

- [x] `.changeset/update-parallel-download.md`：`default: patch`，英文 + zh-TW + zh-CN
- [x] `.trellis/spec/arke-app/backend/update-download.md` 增 “Parallel downloads” 一节，并更新
      Resume / Logging / Tests
- [x] `cargo xtask publish` 与镜像命令不受影响，`CONTRIBUTING.md` 无需改动

## 6. 验证

```powershell
$cargo = "$env:USERPROFILE\.cargo\bin\cargo.exe"
& $cargo fmt --check
& $cargo check -p arke-app
& $cargo nextest run -p arke-app -- update
& $cargo nextest run -p xtask
& $cargo xtask i18n status
```

- [x] `fmt --check` 通过；`check -p arke-app` 通过
- [x] `nextest run -p arke-app -- update`：64/64 通过（含 6 个 `update_fetch` 单测、2 个速度/ETA 单测）
- [x] `nextest run -p xtask`：28/28 通过
- [x] `xtask i18n status`：app.yml 1663 keys，7 语言齐平
- [x] 全量 `nextest run -p arke-app`：2082 个里 2060 过，3 个失败 + 19 个超时都与本任务无关
      （`chinese_file_names_sort_without_panic` 是 Windows 排序差异，`win_inuse` 两条依赖本机进程锁，
      超时是并行跑 GPUI 测试的抖动；见 `12-12-rename-xarke/evidence/rename.md` 的同类记录）
- [x] 实测（GitHub 资产 + 本机代理 7890，`--ignored compares_a_real_download`，
      `xarke-0.43.4.exe` 60,052,480 字节）：1 路 199.6 s（294 KB/s），8 路 60.4 s（971 KB/s），
      **3.30×**，两份文件逐字节相同。镜像对象还没上传（P0 的 `cf` 上传没跑），所以测的是 GitHub 这半条线路

## 7. 回滚点

- 并行只在 `update_fetch::download` 内；把 `plan` 固定返回 `Plan { parts: 1 }` 即退回单连接行为，
  不影响镜像/回退与 UI（UI 只是不显示速度）。
- `.part.map` 是新增旁路文件，删掉不会破坏旧 `.part` 续传。

## 8. 提交

- Phase 3.4：先给提交计划（工作提交 → 归档/日志提交），人工确认后执行；不 amend、不 push。