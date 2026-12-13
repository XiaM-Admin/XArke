# R2 分发通道核实（2026-12-12）

本机实测，命令可直接复现。

## 工具与账号

- CLI：`C:\Users\14244\AppData\Roaming\npm\cf.ps1`（npm 包 `cf` 1.1.0，Cloudflare 官方 CLI），已登录。
- 账号下桶：`ddfiles`、`images`、`xarke`（2026-12-12 创建，规划时为空）。

## 公开访问

```
GET https://xarke.180402.xyz/packs/_probe.txt   Range: bytes=1-3  -> 206 "rob"
GET https://xarke.370888.xyz/packs/_probe.txt   Range: bytes=1-3  -> 206 "rob"
```

- 两个自定义域都 enabled（SSL/ownership active），默认用 `xarke.180402.xyz`，
  `xarke.370888.xyz` 留作镜像。
- 探针对象 `packs/_probe.txt` 已用 `cf r2 objects delete ... --force` 删除，桶已清空。

## 上传/删除

```powershell
cf r2 objects put packs/vlc/3.0.24/x64/payload.zip --bucket-name xarke `
  --file dist/packs/vlc/3.0.24/x64/payload.zip --content-type application/zip --force

cf r2 objects list --bucket-name xarke
cf r2 objects get <key> --bucket-name xarke     # 可选：核对字节
cf r2 objects delete <key> --bucket-name xarke --force
```

- `put` 的 key 中的 `/` 原样保留（dry-run 预览里显示 `%2F` 只是预览编码，实际 key 正确）。
- 删除必须带 `--force`，否则非交互环境会中止。
- 单次 put 上限 300 MB，我们的包 36.8 MB，直接 put 即可。

## 对设计的约束

- 客户端只依赖公开 GET + Range；不需要 S3 凭据，也不需要在应用内配 token。
- 上传是本机发布步骤，不进运行时；CI 以后再接。
- R2 的 `Cache-Control` 目前未设置，发布前决定（建议 `public, max-age=31536000, immutable`，
  按 slot 版本化的对象可以长缓存）。
