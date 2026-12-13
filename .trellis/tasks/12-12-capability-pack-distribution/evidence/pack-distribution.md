# 能力包分发验证记录

日期：2026-12-12。环境：Windows x64，本机 `cf` CLI 1.1.0，桶 `xarke`。

## 体积

| 产物 | 之前 | 之后 |
| --- | --- | --- |
| `arke.exe`（x64 release） | 97.8 MB | **57.3 MB** |
| 安装包 | 56.2 MB | 未实测（本机无 Inno Setup；按载荷占比估算 16 MB 量级） |

- 构建：`cargo xtask build nightly --arch x64` → `dist/arke-0.42.0-nightly.20261212.exe`，
  SHA-256 `416b5b862bcf6847cec1d046d0366cf5a4e69c87fbc3b1ea033dd0b506bff524`。
- 构建日志确认 `staged: 2 capability packs for x64`。

## dist 布局（实测）

```
dist/packs/vlc/3.0.24/x64/payload.zip            36.79 MB
dist/packs/pdfium/160.0.8193.0/x64/payload.zip    3.85 MB
dist/packs/catalog-x64.json
（每个 zip 同名 .sha256）
```

## R2 上传与公网读取

- `cargo xtask packs-publish` 上传 5 个对象（2 包 + 2 校验 + 1 catalog）。
- 公网验证（`xarke.180402.xyz`）：

| URL | HEAD | Range `bytes=0-3` |
| --- | --- | --- |
| `/packs/vlc/3.0.24/x64/payload.zip` | 200, 38 572 836 B, `application/zip` | 206, `PK` |
| `/packs/pdfium/160.0.8193.0/x64/payload.zip` | 200, 4 035 402 B, `application/zip` | 206, `PK` |

- 完整下载 VLC 包后实测 `sha256 = ad8f399f47b584c1f0d3c55b9e171c1219e1bca6fe1e5f1985623fffa26672c1`，
  与 `assets/packs/x64/catalog.json` 的 `archive_sha256` 完全一致。
- 重建后 `dist/packs/catalog-x64.json` 与公网 `packs/catalog-x64.json` 的 SHA-256 均为
  `d372cd091e912f4fa6b56e058d4e29f4e0dc10e554b7dfd1c81507d2b5fdd137`，catalog 无需重传。

## 客户端端到端下载

用临时 `#[ignore]` 测试走真实 `packs::load(PackId::Vlc)`（测试后已删除）：

- 首次：下载 + 校验 36.79 MB 用 11.24 s，通过。
- 修复 `.part` 残留后重跑：8.58 s 通过，缓存目录只剩
  `vlc-3.0.24-x64-ad8f399f47b584c1.zip`（38 572 836 B），不再留同名 `.part`。

## 代码验证

- `cargo test -p arke-app -- packs::`：3 passed。
- `cargo test -p arke-app -- packs:: vlc_runtime:: pdf_runtime::`：25 passed / 5 ignored（junction 等
  Windows 权限测试保持既有 ignore）。
- `cargo xtask i18n status`：7 种语言全部 1661 keys，无缺失。
- 注意：`cargo lint` 在 `arke-core` / `arke-app` 有 300+ 条历史 clippy 告警（本任务之前即存在，
  例如 `cad.rs` 的 `missing_const_for_fn`），本次未扩大范围处理。

## 待办（发布前）

- 本机无 Inno Setup，安装包体积未实测。
- ARM64 包已生成 catalog，但未上传、未做 ARM64 运行时验证。
- 真实首用下载（干净 `%LOCALAPPDATA%` + 打开视频/PDF）尚未跑 GUI 手测。
