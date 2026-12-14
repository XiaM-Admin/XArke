# 设计：更新下载多路分段并行与速度/ETA

## 1. 边界

- 只动“拿到一段字节”和“显示进度”两件事。镜像优先、线路→直连、签名/哈希校验、静默更新状态机都不变。
- 并行只发生在**同一 URL、同一份字节**上；不跨镜像与 GitHub 混拼（换源即整份重来，见 P0 设计）。
- 只用 WinHTTP。每一段一个 `Session` + `Exchange`，各自 30 s 接收超时与系统代理设置。

## 2. 分层

```
update.rs::download_to
  ├─ update_mirror::download   → update_fetch::download → 校验 .minisig/.sha256
  └─ download_from_github      → update_fetch::download → 校验 .minisig/.sha256
                                   ├─ probe（Range: bytes=0-0）
                                   ├─ parallel（update_fetch::segments）
                                   └─ single（win_http::get_resumed_via，现状）
```

新文件 `crates/app/src/update_fetch.rs`：把“把 URL 的一段字节搬进 `.part`”从 `update_mirror.rs` 抽出来，
两条线路共用。`update_mirror::download` 只留“镜像地址 + 镜像签名/哈希”的语义。

## 3. 数据形状

```rust
pub(crate) enum Stop { Caller, Failed(String) }   // 与 update_mirror 现有语义一致，移到这里

pub(crate) struct Plan { total: u64, parts: u64 } // parts = 1 表示单连接

/// 分段计划：把 [0, total) 切成 parts 段，除最后一段外每段等长。
fn segments(total: u64, parts: u64) -> Vec<(u64, u64)>; // 闭区间 [start, end]

/// 按大小分档：>= 16 MB → 8，8–16 MB → 4，4–8 MB → 2，其余 1；单段不小于 2 MB。
fn parts_for(total: u64) -> u64;
```

`update.rs` 的进度回调改为结构体，UI 不再自己猜速度：

```rust
pub(crate) struct Download { pub done: u64, pub total: u64, pub rate: Option<u64> }
pub(crate) fn download(release: &Release, progress: &mut dyn FnMut(Download)) -> ...
```

`UpdateState::Downloading(Release, u64, u64)` → `Downloading(Release, Download)`。受影响处都是
`Downloading(..)` / `(r, ..)` 的匹配，`downloading_text` 与两个测试字面量改一下即可。

## 4. 探测

`Range: bytes=0-0` 打到目标 URL：

- **206** 且正文 1 字节：可并行。若响应能读到 `Content-Range: bytes 0-0/<total>`，要求
  `total == release.size`（`release.size > 0` 时）；读不到就靠后续长度检查。
- **206 但总长不符**：不并行 —— 段必须按 `release.size` 切，两个响应的字节不能拼进一个文件；
  退回单连接，由签名/哈希判定这份字节对不对。
- **200**（服务器忽略 Range）或 **416**（文件为空）：单连接，走现有 `get_resumed_via`。
- 探测本身失败（没连上、超时）：同样单连接，不在这里重试（P0 已有线路回退）。

`arke_remote::http::Exchange` 增加 `content_range_total() -> Option<u64>`：`WinHttpQueryHeaders`
取 `Content-Range`，解析 `/` 后的总长。取不到返回 `None`，不报错。

## 5. 并行写入

- 打开 `.part`：`create(true).truncate(false).read(true).write(true)`，`set_len(total)` 预分配；
  如果已有 `.part.map` 且其中 `v1 <total>` 与本版本一致，用它算出已完成区间，只补缺口。
- 每段一个线程（`thread::scope`，最多 8 个）：自建 `Session::open` + `Exchange`，
  `Range: bytes=<start>-<end>`，收到 chunk 用 `FileExt::write_at(chunk, offset)` 写；
  该段应得字节数 = `end - start + 1`，多收即失败，少收（连接提前结束）也失败。
- 段完成即把 `start-end` 追加进 `.part.map` 并 flush；整份完成才允许进入校验。
- 停止：`AtomicBool stop`。调用方 `progress` 返回 `false` → 置位；每个线程在 64 KB 块边界检查，
  返回 `HttpError::Stopped`；主线程 join 全部后返回 `Stop::Caller`。首错同样置位并记录首个原因。
- 重试：单段失败整份重试一次（清 `.part`/`.part.map`），再失败返回 `Failed(<reason>)`；
  镜像的调用方随后删 `.part` 走 GitHub —— 与 P0 的行为一致，不新增分支。

## 6. 速度与 ETA

- 主线程 100 ms tick 一次：读 `AtomicU64 done`，喂 `RateMeter`（保留最近 2 s 的 `(Instant, bytes)` 采样）。
- `RateMeter::rate() -> Option<u64>`：采样跨度 <1 s 时 `None`（避免首帧爆表）；否则
  `Δbytes / Δsecs`。
- ETA：`rate > 0` 时 `(total - done) / rate` 秒，向下取整；一小时以内 `m:ss`，以上 `h:mm:ss`，
  超过一天就不显示（这种速度下数字没有意义）。
- 格式（`workspace_update.rs`）：
  - `format_speed(1_500_000) == "1.4 MB/s"`，`format_speed(840_000) == "820 KB/s"`；
    1 MB/s 以下一律 KB/s。
  - `eta_of(&Download { done, total, rate })`：`Some("0:38")`、`Some("3:05")`、`Some("1:02:33")`；
    无速率、已下完、速率 0 或超过一天 → `None`。
- 文案：
  - `update.downloading`（保留）：`Downloading %{version}: %{got} / %{total} MB`
  - `update.downloading_speed`（新增，7 语言同占位符）：
    `Downloading %{version}: %{got} / %{total} MB · %{speed} · %{eta}`
- 只有 `rate.is_some()` 才用新 key，未采样到速度时显示原文案，不出现“· ·”空占位。

## 7. 清理规则

`.part.map` 跟随 `.part`：

- `download_to` 开头清理其它版本的 `.part` 时，同时删同名 `.part.map`。
- 镜像失败回退 GitHub 前删两者（P0 已删 `.part`）。
- 哈希/签名失败删两者。
- 成功后 `.part` 改名，`.part.map` 删除。

## 8. 测试

- `update_fetch::tests::segments_cover_the_file_without_gaps`：1/4/8 段与奇数字节数、2 MB 段的边界。
- `parts_for`：3 MB→1，4 MB→2，8 MB→4，16 MB→8，57.3 MB→8。
- `assembly_writes_out_of_order`：真实临时文件 + 假段（倒序写入），读回与按序拼接一致。
- `resume_plan_skips_finished_ranges`：`.part.map` 里两段已完成，计划只剩其余段。
- `RateMeter`：首秒 `None`，稳定采样返回期望速率，长时间无增量速率归零。
- `a_caller_stop_wins_over_a_failing_segment`：所有段同时失败时，调用方的停止仍返回 `Caller`。
- `format_speed` / `eta_of` 的边界（1 MB 分界、跨分钟、跨小时、无速率、已下完、超过一天）。
- `downloading_text`：有速率时含 `MB/s` 与 `m:ss`，无速率时与旧文案逐字相同（人工核对）。

## 9. 被否方案

- **libcurl / reqwest 多线程**：引入新 TLS 栈与二进制体积，且绕开 Windows 代理设置，P0 已明确只用 WinHTTP。
- **跨源分段（镜像补 GitHub 缺段）**：字节相同但签名只能整份验，任何拼接错误都要整份重下；收益小于复杂度。
- **共享一个 `Session` 给所有段**：`Session` 是 `Send+Sync`，但每段独立 `Session` 让代理/超时/连接池互不影响，
  代码也更简单。
- **把速度写进 `UpdateState` 的全局变量**：渲染时读全局状态容易漏掉重绘；放进 `Downloading` 的值里，
  状态更新即重绘。