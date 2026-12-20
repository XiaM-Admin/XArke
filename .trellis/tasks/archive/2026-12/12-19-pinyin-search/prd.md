# 搜索功能支持拼音搜索中文

## Goal

为 Arke 的核心搜索入口增加拼音搜索中文能力，使用户无需切换中文输入法即可通过全拼、首字母简拼或混拼快速找到中文命名的文件、文件夹、命令及设置项，同时保持现有英文/中文精确匹配体验、排序优先级与搜索性能不回退。

## Background & Constraints

- **现有搜索架构**：
  - 当前文件夹过滤（`Scope::Here`）：`crates/core/src/filter.rs`（`filter_entries`、`filter_by_query`）使用 `nucleo::pattern::Pattern` 匹配 `entry.shown_name()`，保留原始排序。
  - 子文件夹搜索（`Scope::Subfolders`）：`crates/core/src/search.rs`（`SearchService`）使用 `nucleo::Nucleo` 异步匹配文件名或相对路径，支持 `NameMatch::Exact` 与 `NameMatch::Similar` 分层。
  - 整机搜索（`Scope::Computer`）：
    - 内置索引：`crates/core/src/index.rs`（`Index::search`、`Overlay::apply`、`PathMatcher`）基于去重名称池与 32-bit `char_mask`（非 ASCII 已置位 `MASK_NON_ASCII` 必定放行）配合 `nucleo` 匹配，经 `crates/core/src/rank.rs`（`match_class`、`merge`、`frecent_hits`）排序；同样覆盖网络共享索引（`NetIndex`）。
    - Everything 后端（默认 `search_use_everything = true`）：`crates/app/src/everything_query.rs` 将查询翻译为 Everything IPC2 搜索串，再经 `PathMatcher` 后筛与 `rank::merge` 重排。`everything-search.md` 规定启用 Everything 时不构建内置索引，且原生 Everything 1.4/1.5 不支持拼音查询中文文件名。
  - 快速跳转 / 命令面板（`Ctrl+T` / `Ctrl+Shift+P`）：`crates/app/src/palette.rs` 调用 `crates/core/src/filter.rs::rank_paths`，并将 `PathMatch::highlights` 传入 GPUI `StyledText::with_highlights`。
  - 设置搜索：`crates/app/src/workspace_settings_search.rs` 对行标题和描述（当前界面语言 + 英文）做空格分词子串匹配。
- **索引兼容约束**：不改变 `index.bin` 磁盘格式（保持 `ARKEIDX7`），不增加全量索引的常驻内存。
- **许可约束**：工作区许可证为 AGPL-3.0-only，依赖须通过 `deny.toml` 许可检查。

## Requirements

### R1. 覆盖范围
- **文件搜索框**：
  - `Scope::Here`（当前文件夹实时过滤，匹配 `shown_name()`，含 `desktop.ini` 本地化显示名）。
  - `Scope::Subfolders`（子文件夹搜索，支持文件名与 `目录\文件名` 相对路径查询，及配合 `content:` 时的前置文件名过滤）。
  - `Scope::Computer`（整机搜索：内置索引、网络共享索引 `NetIndex`、访问历史 `frecent_hits`、实时 `Overlay`）。
- **快速跳转 / 命令面板**：`Ctrl+T` 路径/标签页/工作区搜索及 `Ctrl+Shift+P` 命令搜索，且命中中文字符须输出正确的 UTF-8 字节高亮区间。
- **设置搜索**：Settings 标题栏搜索支持用拼音匹配中文设置项标题与描述，同时保留现有当前语言和英文子串匹配。

### R2. 拼音匹配规则与语法兼容
- **拼音形式**：支持全拼（`baogao` → `报告`）、首字母简拼（`bg` → `报告`）、混拼（`baog` / `bgao` → `报告`）、输入中前缀部分匹配（`baoga` → `报告`）、中英数字混合（`2026bg` / `bg.docx` → `2026报告.docx`）以及多音字（`yinhang` / `hangye` → `银行` / `行业`）。
- **智能大小写（Smart Case）**：仅小写 ASCII 字母可匹配拼音；含大写字母时大写字符仅按字面精确匹配（如 `BG` 不匹配 `报告`，`PDFbg` 可匹配 `PDF报告`）。
- **搜索框语法兼容**：
  - 多词空格 AND 组合（如 `2026 bg`、`nd bg`、`bg ext:pdf`）。
  - 前缀锚定 `^term`（如 `^bg` 匹配 `报告2026.docx`，不匹配 `2026报告.docx`）。
  - 后缀锚定 `term$`（如 `bg$` / `gao$` 匹配 `工作报告`，`ga$` 不应以未完整音节误命中 `工作报告`）。
  - 排除 `!term`（如 `2026 !bg` 排除 `2026报告.docx`）。
  - 显式字面引号 `'term`（用户显式输入 `'bg` 时仅按字面子串匹配，不触发拼音，提供无需设置开关的纯字面逃生口）。
  - 路径分隔符查询（如 `xm\bg` 匹配 `项目\报告.docx`）。

### R3. 结果分层与排序优先级
- **归属主结果**：在 `Scope::Subfolders` 和 `Scope::Computer` 中，连续拼音命中属于主结果（`NameMatch::Exact`），无需用户额外展开“相似结果”；且 `NameMatch::Similar` 必须排除已由 `Exact`（含拼音）命中的条目，防止重复展示。
- **排序优先级**：在整机排序（`crates/core/src/rank.rs::MatchClass`）与快速跳转（`rank_paths`）中，**字面匹配优先级高于拼音匹配，拼音匹配优先级高于散落模糊匹配**：
  `Exact > Prefix > Contains > PinyinExact > PinyinPrefix > PinyinContains > Fuzzy`。
- **增量收窄一致性**：`IndexService` 的输入收窄（`b` → `ba` → `bao` → `baog`）保持单调不漏结果。

### R4. Everything 整机后端兼容策略与文案
- 保持 Everything 透传策略，不破坏 `everything-search.md` 的单索引约束（启用 Everything 时不构建内置索引，也不将拼音展开为正则发往 Everything）。
- 若 Everything 返回中文候选（如用户安装了第三方拼音插件），经由 Arke 统一的 `PathMatcher` 与 `rank` 管道完成拼音校验、排序与高亮。
- 更新 `crates/app/locales/app.yml` 中 `settings.search_use_everything_desc`（7 语种），简明提示原生 Everything 不支持拼音搜索中文，如需整机拼音搜索可关闭此项改用内置索引（或为 Everything 安装拼音插件）。

### R5. 无设置开关默认生效与性能约束
- 默认常开，不新增持久化设置项或设置页开关。
- 纯 ASCII 文件名路径上做到零拼音匹配开销（通过 `is_ascii()` / `MASK_NON_ASCII` 快速跳过）；非拼音查询（纯中文、纯数字、纯大写等）不触发拼音匹配逻辑。

## Acceptance Criteria

- [ ] **AC1（当前文件夹过滤）**：在 `Scope::Here` 中输入全拼（`baogao`）、简拼（`bg`）、混拼（`baog`）、多音字（`yinhang` / `hangye`）、中英混合（`2026bg`）及带语法词（`^bg`、`bg$`、`2026 !bg`、`bg ext:docx`），可准确过滤包含中文或 `desktop.ini` 中文显示名的条目，且输入 `'bg` 或 `BG` 不触发拼音误命中。（对应 R1, R2）
- [ ] **AC2（子文件夹搜索）**：在 `Scope::Subfolders` 中输入拼音（含单文件名 `bg`、相对路径 `xm\bg`、否定词 `2026 !bg`、`bg content:invoice`），连续拼音命中出现在主结果（`Exact`）中，切换到 `Similar` 时不重复且按精确/拼音优先于模糊排序。（对应 R1, R2, R3）
- [ ] **AC3（整机内置索引与排序）**：在 `Index::search`、`Overlay::apply`、`PathMatcher`、`frecent_hits` 及 `IndexService::search_until` 中，拼音查询能准确命中中文文件名与中文目录路径（`xm\bg`）；连续打字增量收窄不漏结果；`rank::rerank` 按 `Exact > Prefix > Contains > PinyinExact > PinyinPrefix > PinyinContains > Fuzzy` 排序，`IndexHit.highlights` 为合法 UTF-8 字节区间。（对应 R1, R2, R3）
- [ ] **AC4（Ctrl+T 与命令面板）**：`filter::rank_paths` 与 `palette.rs` 支持拼音匹配中文路径和中文命令，输出的 `highlights` 全部落在合法字符边界且非重叠有序，对应中文字符正确高亮。（对应 R1, R2, R3）
- [ ] **AC5（设置搜索）**：`workspace_settings_search` 支持用全拼/首字母简拼/多词组合搜索中文设置项标题与描述，标题命中仍排在描述命中之前，且现有中文与英文搜索行为不受影响。（对应 R1, R2）
- [ ] **AC6（Everything 兼容与说明）**：`everything_query` 仍透传原查询不破坏单索引契约；当 Everything 返回中文候选时 `PathMatcher` 可通过拼音匹配并产出高亮；`settings.search_use_everything_desc` 已更新 7 语种说明。（对应 R4）
- [ ] **AC7（零回退与质量门禁）**：`ARKEIDX7` 索引格式不变；纯英文/中文现有测试全部通过；`cargo lint`、`cargo nextest run -p arke-core`、`cargo nextest run -p arke-app`、`cargo deny check`（若环境可用）全部通过。（对应 R5）

## Out of Scope

- 文件内容搜索（`content:`）正文拼音匹配
- 文件列表 TypeAhead 键入定位的拼音匹配
- 为原生 Everything 1.4/1.5 绕过单索引约束或展开正则模拟拼音查询
- 新增设置页开关或双拼方案配置 UI
