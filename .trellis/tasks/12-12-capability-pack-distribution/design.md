# 设计：能力包按需分发（VLC / PDFium）

## 1. 边界与总体形状

```
build.rs ──(catalog.json: id/version/arch/sha256/size)──▶ EXE 内嵌"包身份"
                                                              │
Quick Look 打开视频/PDF                                          ▼
  └─ 后台线程 packs::ensure(id) ──▶ 已缓存? ──是──▶ 校验 ──▶ 交给 host 进程
                                      │否
                                      ▼
                          R2 下载(.part, 续传/取消/进度) ──▶ 包级 sha256
                                      ▼
                         解压到 staging ──▶ 逐文件 sha256 ──▶ 原子发布
                                      ▼
                          host 进程加载（VLC: video_host / PDFium: pdf_host）
```

- 调用边界不变：VLC 仍只在 `video_host` 子进程加载，PDFium 仍只在 `pdf_host` 子进程加载。
  变化只在"载荷从哪里来"。
- 唯一新增的信任根是**编译期钉进 EXE 的包级 sha256**；R2 只是可替换的哑存储，
  不引入第二套签名/密钥，也不绕过 `update_sig` 的更新信任链。

## 2. 包清单（catalog）

新增 `crates/app/assets/packs/<arch>/catalog.json`，由 `cargo xtask packs` 生成，随构建嵌入：

```json
{
  "schema": 1,
  "packs": [
    {
      "id": "vlc",
      "version": "3.0.24 Vetinari",
      "slot": "3.0.24",
      "arch": "x64",
      "url": "https://xarke.180402.xyz/packs/vlc/3.0.24/x64/payload.zip",
      "archive_sha256": "…",
      "archive_len": 38504113,
      "unpacked_len": 82514438,
      "file_count": 243,
      "files": [{"path": "libvlc.dll", "size": 123, "sha256": "…"}],
      "source": "VideoLAN VLC 3.0.24 …"
    },
    {
      "id": "pdfium",
      "version": "160.0.8193.0",
      "slot": "160.0.8193.0",
      "arch": "x64",
      "url": "https://xarke.180402.xyz/packs/pdfium/160.0.8193.0/x64/payload.zip",
      "archive_sha256": "…",
      "archive_len": 4037000,
      "unpacked_len": 7864320,
      "file_count": 22,
      "dll_sha256": "c77f05e6…"
    }
  ]
}
```

- `version` 保留完整身份（VLC 含代号，和 manifest 一致），`slot` 是 URL 安全的目录名；
  VLC 的 key 用 `3.0.24` 而不是 `3.0.24 Vetinari`（空格不该进 URL）。
- `url` 默认域 `https://xarke.180402.xyz`（已核实公开可读、支持 Range）；
  构建时 `ARKE_PACKS_BASE_URL` 可整体覆盖，备用域 `xarke.370888.xyz` 先记录不启用。

- `url` 的域名来自构建环境 `ARKE_PACKS_BASE_URL`，未设置时用默认常量；
  key 的规则固定为 `packs/<id>/<slot>/<arch>/payload.zip`，方便 `cf` CLI 直传。
- 单个包的 manifest 仍在 `payload.zip` 内（现状不变），catalog 只负责"下载前就知道该拿什么、
  校验什么"，避免先下 36 MB 才发现版本不对。
- 嵌入方式：`build.rs` 用 `include_str!` 把 catalog 编进 `packs::CATALOG`，
  不再 `include_bytes!` 载荷。发行构建要求 catalog 存在且两个包齐全；dev 构建允许为空。

## 3. 构建开关

| 构建 | 行为 |
| --- | --- |
| `dev`（默认） | 不要求载荷；有 `ARKE_EMBED_PAYLOADS=1` 时仍内嵌，便于离线调试 |
| `stable/rc`（默认） | 只嵌 catalog；`arke_vlc_payload` / `arke_pdfium_payload` 不再置位 |
| `stable/rc` + `ARKE_EMBED_PAYLOADS=1` | 旧的"完整包"行为，保留给本地排障与紧急回退，不作为发布物 |

`build.rs` 的断言从"发行构建必须有 payload"改为"发行构建必须有 catalog 且包含本架构两个包"。

## 4. 运行时模块

新建 `crates/app/src/packs.rs`，把两个 runtime 模块中重复的部分收敛：

```rust
pub(crate) enum PackId { Vlc, Pdfium }

pub(crate) struct Acquired {
    pub(crate) dir: PathBuf,
    /// VLC: libvlc.dll 的 sha256；PDFium: 固定 DLL sha256。传给 host 做身份握手。
    pub(crate) identity: String,
    pub(crate) version: String,
    pub(crate) official: bool,
}

/// 后台线程调用。`progress` 只在真正下载时被调用；`cancel` 返回 true 即中止并保留 .part。
pub(crate) fn ensure(
    id: PackId,
    progress: &mut dyn FnMut(u64, Option<u64>) -> bool,
) -> Result<Acquired, PackError>;
```

- `ensure` 的顺序：缓存命中并校验通过 → 直接返回；否则加身份锁 → 下载 → 校验 →
  交给现有 `vlc_runtime::publish` / `pdf_runtime::extract` 的校验发布流程。
- 复用而非重写：`vlc_runtime.rs` 的 `safe_relative`、`Inventory`、`manifest_hash`、`publish`、
  `verified`、`Lock` 保持原样，只把 `payload()` 的来源从 `include_bytes!` 扩成
  `PayloadSource::{Embedded(&'static [u8]), Download(&'static CatalogEntry)}`。
- `pdf_runtime.rs` 目前校验单 DLL + manifest；保持不变，下载路径只是把 bytes 换成文件流。
- 缓存位置不变（`%LOCALAPPDATA%\Arke\runtimes\vlc\…`、`%LOCALAPPDATA%\Arke\pdfium\…`），
  这样已有用户的缓存可直接命中，不需要迁移。
- 下载临时文件：`%LOCALAPPDATA%\Arke\packs\downloads\<id>-<arch>-<sha256 前 16>.part`；
  发布成功后删除（不保留 36 MB 压缩包，只留解压树）。

## 5. 下载器

- 复用 `win_http::get_resumed_via`：已支持 `Range` 续传、200/206/416、进度回调返回 `false` 取消、
  WinHTTP 系统代理；不需要新写 HTTP 客户端。
- 失败分类映射到 `PackError`：无网/超时、HTTP 404/403、sha256 不符、磁盘不足、包版本与 catalog 不符。
- 重试策略：单次下载内部不重试；UI 层给"重试"按钮，最多自动重试 1 次（间隔 2 s），
  避免无网时形成重试风暴。
- 下载完成的包级校验：长度等于 `archive_len` 且 sha256 等于 `archive_sha256`，否则删除 `.part`
  并报"下载内容不完整"。

## 6. UI 契约

### 6.1 Quick Look 视频

- `VideoUiState` 增加 `Acquiring { done, total }`（或复用 `Loading` 加进度字段）。
- `Shell::open_video_player` 的后台线程先 `packs::ensure(Vlc, …)`，进度通过**已有的**
  `flume::Receiver<VideoEvent>` 回传：新增 `VideoEvent::Acquiring { done: u64, total: Option<u64> }`。
  这样不需要新的线程/轮询通道，UI 的 `consume_video_events` 批量处理保持不变。
- 卡片内画一条进度条 + "正在下载视频引擎 12.3 / 36.8 MB" + 取消按钮；
  取消 → 后台线程在下次 progress 回调返回 false → 关闭会话，保留 `.part` 供续传。
- 失败：`VideoUiState::Unsupported` 继续存在，但文案改为分类原因（无网 / 下载失败 / 包损坏），
  并给出"重试"和"导入离线包"两个入口。

### 6.2 Quick Look PDF

- `pdf_session` / `PdfEvent` 同样增加 `Acquiring`；`shell.rs` 的 PDF 打开路径做相同处理。
- PDF 的降级文案与视频共用一套本地化键，避免两处措辞漂移。

### 6.3 设置 › 能力包

- 新增一节（建议放在 Settings › About 之上或 Files 之下）：两行 `视频引擎 (VLC 3.0.24)` /
  `PDF 引擎 (PDFium 160.0.8193.0)`，显示：已安装 / 未安装 / 版本不符。
- 操作：下载、重新下载、检查更新、导入离线包（文件选择器选 `payload.zip`）。
- 导入与下载走**同一个** `packs::install_from_file` / `packs::ensure` 校验路径，
  不另写一套信任逻辑。

## 7. 更新与回滚

- `packs::ensure` 在开始下载/发布前检查 `update::is_replacing()`；替换窗口内直接返回
  `PackError::Updating`，UI 显示"正在更新 Arke，稍后重试"。
- 包版本目录天然隔离新旧版本；新 EXE 只认自己 catalog 里的 sha256，旧包不会被误用。
- 回滚：删除 `dist` 新包、恢复 `ARKE_EMBED_PAYLOADS=1` 即可回到当前形态；
  已下载的缓存目录不影响旧版本（身份目录不同）。
- 清理：沿用现有 `record_use` marker 语义；本期只做"发布成功后删 `.part`"，
  不做跨版本 GC（列为后续项）。

## 8. 许可与合规

- `payload.zip` 内已含 `COPYING.txt`/`AUTHORS.txt`（VLC）与 `LICENSE`（PDFium），随包落盘后
  仍可通过 About › Licenses 打开所在目录查看。
- `THIRD_PARTY_NOTICES.md` 与 About 的说明从"内嵌于 EXE"改为"首次使用时下载，位置 …"；
  FAAD/GPL 的未决审计状态照旧保留，不因分发方式改变。
- R2 分发不改变 AGPL-3.0 的源码提供义务；包内 notices 与仓库声明保持一致。

## 9. 风险与权衡

| 风险 | 影响 | 处理 |
| --- | --- | --- |
| 首次预览要等 36.8 MB | 首用体验变差 | 进度可见、可取消、可续传；PDF 包只有 ~4 MB |
| R2 单点/被墙 | 下载失败 | 域名走自定义域；失败可导入离线包；后续可加镜像列表 |
| 下载的 DLL 被杀软隔离 | 预览不可用 | 校验失败/文件缺失走"重新下载"；日志记录具体文件 |
| 包与 EXE 版本错配 | host 拒绝启动 | catalog 钉死 sha256 + 版本，host 侧已有握手 |
| 用户手动替换缓存 | 安全风险 | 现有 staging + 逐文件校验 + 不跟随 reparse point，沿用 |
| 离线用户 | 无法预览 | lite 版 + 离线包导入（已确认） |

## 10. 兼容性

- 已安装用户的旧缓存目录继续有效（路径与身份算法不变）。
- `ARKE_VLC_RUNTIME_DIR` / `ARKE_PDFIUM_DLL` 开发覆盖保留，优先级不变。
- 更新器、installer 不改；安装包只是变小。portable 版行为一致。

## 11. 发布布局（dist）与 R2 上传

`cargo xtask build` 在现有 exe/setup/notes 之外，把能力包按**上传键路径**复制进 `dist/`：

```
dist/
  arke-0.42.0.exe
  arke-0.42.0-setup.exe
  arke-0.42.0.md
  packs/
    vlc/3.0.24/x64/payload.zip
    vlc/3.0.24/x64/payload.zip.sha256
    vlc/3.0.24/arm64/payload.zip
    vlc/3.0.24/arm64/payload.zip.sha256
    pdfium/160.0.8193.0/x64/payload.zip
    pdfium/160.0.8193.0/x64/payload.zip.sha256
    pdfium/160.0.8193.0/arm64/payload.zip
    pdfium/160.0.8193.0/arm64/payload.zip.sha256
    catalog-x64.json
    catalog-arm64.json
```

- `dist/packs/` 的子树就是 R2 键去掉 `packs/` 前缀后的部分：上传时
  `key = "packs/" + 相对 dist/packs/ 的路径`（对象键必须带 `packs/`，客户端请求的正是
  `/packs/<id>/<slot>/<arch>/payload.zip`）。
- 新增 `cargo xtask packs-publish [--dry-run] [--bucket xarke]`：遍历 `dist/packs/`，
  对每个文件调用
  `cf r2 objects put <key> --bucket-name <bucket> --file <path> --content-type <mime> --force`；
  `--dry-run` 只打印命令。
- MIME：`payload.zip` → `application/zip`；`.sha256` → `text/plain`；`catalog-*.json` →
  `application/json`。
- 上传后自检：`cf r2 objects list --bucket-name xarke` 核对 key，再对
  `https://xarke.180402.xyz/packs/vlc/3.0.24/x64/payload.zip` 发一次 `Range: bytes=0-3`
  确认 206（本次规划已用探针验证过该行为，探针对象已删除）。
- 发布顺序：先传包，再发新版 EXE；旧版 EXE 只认旧 catalog，提前上传新包不会影响它。
- 回滚：R2 对象按 slot 区分版本，删除新 slot 即可；`dist/` 由 `xtask build` 重建。
