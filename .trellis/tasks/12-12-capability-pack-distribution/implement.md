# 实施计划：能力包按需分发（VLC / PDFium）

## 前置确认

- [ ] 用户已确认：lite 单变体 + 离线包导入（本任务 PRD 已记录）。
- [x] R2 桶：`xarke` 已存在（本机 `cf` CLI 1.1.0 已登录，账号下可见）。
- [x] 公开域：`xarke.180402.xyz`（默认）、`xarke.370888.xyz`（备用）均 enabled；
      公开 GET + `Range: bytes=1-3` 返回 206 已用探针验证，探针对象已删除。
- [x] `cf r2 objects put <key> --bucket-name xarke --file <zip>` 的 key 保留 `/`（已实测）。
- [ ] 发布前确认两个域名的缓存策略（`Cache-Control` 由 R2 元数据或 Cloudflare 规则决定）。

## 有序实施

1. **catalog 与构建开关**
   - `tools/xtask`：新增 `packs` 子命令，读取 `assets/vlc/<arch>/payload.zip` 与
     `assets/pdfium/<arch>/payload.zip`，输出 `crates/app/assets/packs/<arch>/catalog.json`
     （id/version/arch/url/archive_sha256/archive_len/unpacked_len/file_count）。
   - `crates/app/build.rs`：改为嵌入 catalog；移除默认 `include_bytes!`；
     新增 `ARKE_EMBED_PAYLOADS=1` 保留旧行为；发行构建断言 catalog 完整。
   - 验证点：`cargo build` 在无载荷、有 catalog 时通过；`dist` EXE 体积回落到 ~57 MB。

2. **packs 模块（核心）**
   - 新增 `crates/app/src/packs.rs`：`PackId`、`CatalogEntry`、`PackError`、
     `PayloadSource`、`ensure`、`install_from_file`、`state`（已安装/缺失/版本不符）。
   - `vlc_runtime.rs`：`payload()` 改成按 `PayloadSource` 返回；`prepare_once` 接收
     `ensure` 的结果；保留原有 `publish`/`verified`/`Lock` 与全部测试。
   - `pdf_runtime.rs`：同样接入 `PayloadSource`；保留 DLL 固定 sha256 校验。
   - 验证点：现有 `vlc_runtime::tests::*` 与 `pdf_runtime` 测试不改语义即通过；
     新增下载源测试。

3. **下载器**
   - `packs::download`：`.part` + `win_http::get_resumed_via` + 长度/哈希校验；
     取消 = progress 返回 false；失败分类。
   - 单元测试：续传（先写半个文件再下）、哈希不符删除、404、取消保留 `.part`、
     两个进程同时下载同一包只发布一次（复用 `two_processes_publish_one_runtime` 的模式）。

4. **视频链路**
   - `shell.rs` / `video_host.rs` / `explorer_preview.rs`：
     `VideoEvent::Acquiring { done, total }`；`VideoUiState::Acquiring`；卡片进度条 + 取消；
     失败文案分类 + 重试 + 导入入口。
   - 注意：`open_video_player` 仍在后台线程；`is_replacing()` 检查放在 ensure 之前。

5. **PDF 链路**
   - `pdf_session.rs` / `shell.rs` / `explorer_preview.rs`：同样的 `Acquiring` 事件与卡片状态；
     与视频共用本地化文案键。

6. **设置 › 能力包**
   - 新增区块：两行状态 + 下载/重新下载/检查更新/导入；
     导入走 `install_from_file`，文件选择用现有 `win_picker`。

7. **许可、文档、变更记录**
   - `THIRD_PARTY_NOTICES.md`、About › Licenses 的措辞改为"随包下载"；
   - `.changeset/` 一条 minor（en + zh-TW + zh-CN）；
   - `.trellis/spec/arke-app/backend/media-hosts.md` 增加"载荷来源与下载"一节（或新增 spec 文件）。

8. **dist 与发布**
   - `cmd_build`：把 `assets/{vlc,pdfium}/<arch>/payload.zip` 按
     `dist/packs/<id>/<slot>/<arch>/payload.zip` 复制，并写 `.sha256` 与
     `dist/packs/catalog-<arch>.json`。
   - 新增 `cargo xtask packs-publish [--dry-run] [--bucket xarke]`：遍历 `dist/packs/`，
     逐文件调用 `cf r2 objects put <key> --bucket-name <bucket> --file <path>
     --content-type <mime> --force`；缺 `cf` 时报可读错误。
   - 上传后核对：`cf r2 objects list --bucket-name xarke`，再对
     `https://xarke.180402.xyz/packs/vlc/<slot>/<arch>/payload.zip` 请求
     `Range: bytes=0-3` 确认 206。
   - 对象键 = `packs/` + 相对 `dist/packs/` 的路径（`cf` 的 put 不接受 `--force`）。

## 验证命令

```powershell
cargo fmt --all --check
cargo lint
cargo test -p arke-app -- --test-threads=1
cargo xtask packs --arch x64
cargo xtask build stable --arch x64
cargo xtask packs-publish --dry-run
cargo xtask build stable --arch arm64   # 若本机无 ARM64 工具链，记录为未验证
```

`cargo xtask build` 之后检查 `dist/packs/` 的四个 payload 与 catalog 是否齐全；
正式上传时去掉 `--dry-run`，再用 `cf r2 objects list --bucket-name xarke` 核对。

手工矩阵（隔离 `LOCALAPPDATA`）：

| 场景 | 期望 |
| --- | --- |
| 干净配置 + 联网，空格打开视频 | 卡片显示进度 → 播自动开始 |
| 干净配置 + 联网，打开 PDF | 同上（~4 MB） |
| 断网 + 无包 | 分类提示 + 导入入口，不崩溃 |
| 下载中取消，再打开 | 从断点续传 |
| 篡改 R2 对象一个字节 | 校验失败，不加载，提示可读 |
| 两个进程同时首用 | 只发布一次，两个都能播 |
| 更新替换窗口内打开视频 | "正在更新"提示，不发布 |
| 导入离线包后断网 | 立即可预览 |
| 旧版本缓存目录存在 | 新 EXE 命中或重建，不误用 |

## 风险文件与回滚点

- 高风险：`crates/app/build.rs`（发行断言）、`crates/app/src/vlc_runtime.rs`（安全边界）、
  `crates/app/src/shell.rs`（线程规则）、`tools/xtask/src/main.rs`（打包）。
- 回滚点 1：catalog 接入后、下载器之前——可恢复 `include_bytes!` 并保持旧发布。
- 回滚点 2：UI 接入前——`packs::ensure` 可先用本地文件模拟，播放链路不受影响。
- 回滚点 3：发布前——`ARKE_EMBED_PAYLOADS=1` 可产出与当前一致的完整包。

## 交付前检查

- [ ] `prd.md` 的验收项逐条有对应验证记录。
- [ ] spec 已更新（载荷来源、缓存身份、下载失败矩阵）。
- [ ] 体积实测记录（EXE / setup / 包）写入任务 evidence。
- [ ] 许可证措辞与包内 notices 一致。
