# Arke 云端第三方插件平台 — 总执行计划

## 执行策略

本项目体量较大，按 8 个可独立验证、独立归档的子任务分波次推进。每次只激活当前要实现的子任务（`python ./.trellis/scripts/task.py start <child-dir>`），不在父任务上直接编码；所有子任务归档完成后，在父任务执行跨模块全量集成验收。

## 依赖 DAG 与执行波次

```text
Wave 1 (底座)
  └── [1] 12-19-plugin-core-runtime

Wave 2 (分发与市场)
  └── [2] 12-19-plugin-r2-registry          (依赖 #1)

Wave 3 (首批核心扩展点 — 可并行或顺次推进)
  ├── [3] 12-19-plugin-ext-actions-preview  (依赖 #1, #2)
  ├── [5] 12-19-plugin-ext-columns-metadata (依赖 #1)
  ├── [6] 12-19-plugin-ext-search-commands  (依赖 #1)
  └── [7] 12-19-plugin-ext-sidebar-ui       (依赖 #1)

Wave 4 (真实内置迁出验证)
  └── [4] 12-19-plugin-migrate-builtins     (依赖 #1, #2, #3)

Wave 5 (生态收官与开发者 SDK)
  └── [8] 12-19-plugin-ext-hooks-themes-sdk (依赖 #1–#7)
```

## 推荐执行顺序（顺序单线最稳路径）

1. `12-19-plugin-core-runtime` — 跑通 `crates/plugins` + Wasmtime Component Model + 沙箱 + fixture `.wasm` 单测
2. `12-19-plugin-r2-registry` — 跑通 R2 签名索引、三层源、事务安装/更新/回滚、设置页市场 UI 与 `xtask` 发布链
3. `12-19-plugin-ext-actions-preview` — 跑通右键动作 + 声明式参数表单 + OpCenter/Toast + 预览/Quick Look
4. `12-19-plugin-migrate-builtins` — 用真实业务将 `compress_excel` 与 `convert_image` 迁出为官方 R2 云端 WASM 插件，端到端打通“构建 → 签名 → R2 → 安装 → 执行”
5. `12-19-plugin-ext-columns-metadata` — 接入详情视图自定义列、文件徽章与属性卡片
6. `12-19-plugin-ext-search-commands` — 接入全局搜索源、自定义过滤/文本抽取与命令面板命令
7. `12-19-plugin-ext-sidebar-ui` — 接入独立侧边面板与安全声明式 UI 树协议
8. `12-19-plugin-ext-hooks-themes-sdk` — 接入事件钩子、纯数据主题/图标包，输出 `arke-plugin-sdk`、示例插件与开发者文档
9. 父任务集成验收 — 跨子任务回归、文档同步（更新 `.trellis/spec/arke-app/backend/plugins.md` 及新增插件平台 spec）与发布前检查

## 通用验证门禁（每个子任务完成前必跑）

- `cargo test --workspace`（含新增单元测试与 GPUI 集成测试）
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo deny check`（验证新增依赖许可与来源合规）
- 涉及 UI 文案时，确保 `crates/app/locales/` 多语言键齐全且通过 `ui_text_comes_from_locales` 测试
- 涉及 `settings.json` 时，必须覆盖 `parse_settings` 与 `parse_export` 双向兼容测试

## 风险点与回滚点

- **回滚点 A（Wave 1 后）**：`crates/plugins` 为全新独立 crate，尚未侵入 `crates/app` 主流程，改动零影响。
- **回滚点 B（Wave 2 后）**：市场 UI 仅影响「设置 › 插件」页面，不影响文件浏览、预览与右键操作。
- **回滚点 C（Wave 4 迁出前）**：`compress_excel` / `convert_image` 在确认云端包可安装运行并完成全量等价测试前，不删除原内置代码。
