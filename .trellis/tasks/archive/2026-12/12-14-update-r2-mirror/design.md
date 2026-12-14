# 设计：更新下载的 R2 官方镜像

## 1. 边界

```
发布侧（xtask）                         客户端（arke-app）
dist/xarke-<v>-*.exe(.sha256/.minisig)   Release { exe_url, sig_url, sha_url, mirror }
        │                                      │
        └─ cargo xtask mirror <v> ──▶ R2 ──▶ update_mirror::download
           releases/v<v>/<name>                │ 失败/过慢
                                               └─▶ update_route::fetch（用户线路）─▶ GitHub 直连
```

- 新增 `crates/app/src/update_mirror.rs`：镜像 URL、镜像下载、镜像侧签名/哈希校验、慢速判定。
- `update.rs`：`Release` 增加 `mirror`，`pick_for` / `pick_from_feed_for` 构造镜像 URL；`download_to` 编排“镜像 → 现有流程”。
- `build_info.rs` / `build.rs`：新增构建期常量 `ARKE_RELEASES_MIRROR`（默认空；`cargo xtask build` 注入默认域名）。
- `tools/xtask`：新增 `mirror <version>` 子命令与测试；`cmd_publish` 末尾打印提示；`CONTRIBUTING.md` 增加一步。

## 2. 数据形状

```rust
// update_mirror.rs
pub(crate) struct Mirror {
    pub(crate) exe_url: String,
    pub(crate) sig_url: String,
    pub(crate) sha_url: Option<String>,
}

impl Mirror {
    /// None: 构建没有镜像（开发构建 / 显式关闭）。
    pub(crate) fn for_version(version: &str, exe_name: &str, has_sha: bool) -> Option<Self>;
    fn at(base: &str, version: &str, exe_name: &str, has_sha: bool) -> Self; // 去尾 `/`
}

// update.rs
pub(crate) struct Release {
    // ... 现有字段
    pub(crate) mirror: Option<update_mirror::Mirror>,
}
```

URL 规则：`<base>/v<version>/<exe_name>`，签名/哈希分别为 `<exe_url>.minisig`、`<exe_url>.sha256`。
`base` = `build_info::RELEASES_MIRROR`，例如 `https://xarke.180402.xyz/releases`。

`pick_for` 拆成 `pick_for_at(..., mirror_base)`（生产包装 `pick_for` 传常量，测试传样例）以便单测；
`pick_from_feed_for` 直接用 `Mirror::for_version`。

## 3. 下载流程（`download_to`）

```
清理过期 .part
if release.mirror:
    match update_mirror::download(release, mirror, &part, progress):
        Downloaded(bytes)            -> 跳到收尾（已验签、已校验哈希）
        CallerStopped                -> 返回 HttpError::Stopped（不重下）
        Failed(reason)               -> log info；删除 .part；进入 GitHub 流程
下载线路 → GitHub 直连（现有逻辑：Range 续传、线路失败回退直连、签名失败时线路→直连重试）
校验 GitHub 的签名与 `.sha256`
收尾：删除旧目标，.part 改名
```

镜像失败即删 `.part`：镜像返回错误页时可能已写入错误字节，续传给 GitHub 会把垃圾拼进文件，
最终签名失败且没有“从头再来”的机会。重下 15–57 MB 的代价低于把损坏文件装上去或让用户重试整个更新。

镜像请求的代理：`update_route::current().proxy()`（仅当用户配置的是 HTTP 代理）；镜像 URL 不套用线路的
`prefix`。GitHub 地址仍完全走 `update_route::fetch`，语义不变。

## 4. 镜像下载与校验（`update_mirror::download`）

1. 打开（或续传）`<dir>/<exe_name>.part`，`get_resumed_via(mirror.exe_url, ..., proxy)`。
2. progress 包装：
   - 先调用调用方的 `progress`；返回 `false` → 记 `caller_stopped`，停止。
   - 再检查慢速/大小：`Content-Length` 与 `release.size` 不一致（两者都已知时）→ 停止并记原因；
     15 s 预热后累计速率 < 32 KB/s → 停止并记 `too slow`。
3. `Stopped` 由上面的布尔标记归类：`CallerStopped` 或 `Failed("too slow"/"size")`；其它 `HttpError` →
   `Failed("network: ...")`。
4. 读文件字节 → 校验 `.minisig`（`update_sig::verify(bytes, sig, exe_name, version)`）→ 校验 `.sha256`
   （与 GitHub 流程同一比较逻辑）→ 返回 bytes。
5. 任一步失败 → `Failed(...)`；签名失败在内部按现有风格 `log::warn` 一条英文原因。

错误类型（仅内部使用，不进 `UpdateError`）：

```rust
pub(crate) enum Stop {
    Caller,
    Failed(String), // 英文技术原因，只用于日志
}
```

## 5. 构建期开关

- `crates/app/build.rs`：`let mirror = env_or("ARKE_RELEASES_MIRROR", String::new);`
  `cargo:rustc-env=ARKE_RELEASES_MIRROR={mirror}`；模块文档补一行。
- `crates/app/src/build_info.rs`：`pub(crate) const RELEASES_MIRROR: &str = env!("ARKE_RELEASES_MIRROR");`
- `tools/xtask/src/main.rs::cmd_build`：`.env("ARKE_RELEASES_MIRROR", releases_mirror())`，
  `fn releases_mirror()` 先读同名环境变量，否则 `https://xarke.180402.xyz/releases`。
- 结果：`cargo xtask build` / nightly / release 自动带镜像；`cargo build`、`cargo test` 为空，测试不会发网络请求。

## 6. 发布侧命令

```
cargo xtask mirror <version> [--from-github] [--bucket <name>] [--dry-run]
```

- 扫描 `dist/`，只取文件名以 `<prefix>-<version>` 开头且下一个字符是 `.` 或 `-` 的
  `*.exe` / `*.sha256` / `*.minisig`（`xarke-` 与 `arke-` 两个前缀）。
- `--from-github`：CI 发布后本地没有 `.minisig` 时，从 `https://github.com/<repo>/releases/download/v<version>/<name>`
  下载已签名资产到 `dist/mirror-v<version>/`，逐个校验 exe 的 `.sha256`，再从该目录上传。
  GitHub 资产 CDN 偶发 TLS 握手失败（本机实测约 1/8），24 个 URL 一次全过很难，所以 HEAD 与下载各重试 3 次、
  间隔 700 ms；404 是确定答案，不重试。
- 每个 exe 必须同时存在 `.sha256` 与 `.minisig`，否则报错退出（避免镜像半套资产）。
- key = `releases/v<version>/<文件名>`；MIME：exe `application/octet-stream`，文本 `text/plain`。
- 调用 `cmd /C cf r2 objects put <key> --bucket-name <bucket> --file <path> --content-type <mime>`，
  与 `cmd_packs_publish` 相同；`--dry-run` 只打印命令（`--from-github` 时用 HEAD 判断存在性，
  不下载）。
- `cmd_publish` 末尾打印 `next: cargo xtask mirror <version> --from-github`。

CI（`release.yml`）保持只发 GitHub；`cf` 不在 runner 上，发布者在本地补跑。后续若要 CI 自动上传，
另加 R2 S3 凭据与 `aws s3 cp`，不在本任务范围。`curl` 走系统代理设置（`HTTPS_PROXY`）。

## 7. 兼容与发布顺序

1. 先发客户端：镜像字段指向尚不存在的对象 → 404 → 回退 GitHub，只多一次失败请求。
2. 下一次发布：`xtask publish` 后跑 `xtask mirror <version>`；从该版本起镜像生效。
3. 旧版本（≤0.43.4）不认识镜像，无需补传。
4. 用户线路（mirror prefix / HTTP proxy）继续可用；镜像优先不影响它们。

## 8. 测试

- `update_mirror::tests`：
  - `at()` 生成三个 URL、去掉 base 尾部 `/`、`has_sha=false` 时无哈希 URL。
  - 慢速判定纯函数：14 s 不判慢；20 s / 100 KB 判慢；20 s / 1 MB 不判慢。
- `update` tests：
  - `pick_for_at` 带样例 base → `mirror` 的 URL 正确；base 空 → `None`。
  - 现有 `Release` 字面量补 `mirror: None`。
  - 更新 `Release` 相等比较不受影响。
- `xtask` tests：
  - 文件名过滤只收目标版本（含 `-setup`、`-arm64`、legacy 前缀；排除 `0.43.40`）。
  - key / MIME 映射。
- 不新增联网单测；手动验证用 `--dry-run`（无需 `cf`）。

## 9. 被否决的方案

- **只改默认线路到第三方 GitHub 镜像**：信任与可用性都不可控，且违反“不替用户选线路”。
- **镜像优先 + 不做低速判定**：镜像假死时用户一直等，回退 GitHub 至少给一条出路。
- **镜像失败后保留 `.part` 续传 GitHub**：错误页写入后无法安全续传，见 §3。
- **更新检查也走镜像清单**：需要新的签名清单格式与解析器，超出“下载慢”的反馈范围，列为后续任务。
