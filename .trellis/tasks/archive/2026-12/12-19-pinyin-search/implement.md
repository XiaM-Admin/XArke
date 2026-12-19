# 实施计划：搜索功能支持拼音搜索中文

## 执行顺序（Checklist）

1. **依赖与许可配置**
   - [ ] `Cargo.toml`：`[workspace.dependencies]` 新增 `ib-matcher = { version = "0.4", default-features = false, features = ["std", "perf", "pinyin"] }`（带注释说明用途与 MIT 许可）。
   - [ ] `crates/core/Cargo.toml`：引入 `ib-matcher.workspace = true`。
   - [ ] `THIRD_PARTY_NOTICES.md`：补充 `ib-matcher`（MIT）第三方声明段落。

2. **核心拼音匹配模块（`crates/core/src/pinyin.rs`）**
   - [ ] 创建 `crates/core/src/pinyin.rs` 并在 `crates/core/src/lib.rs` 声明 `pub mod pinyin;`。
   - [ ] 实现全局 `OnceLock<PinyinData>`、`HybridMatcher`（`new`、`has_pinyin`、`has_pinyin_negation`、`is_excluded_by_pinyin`、`score`、`indices`）、高亮区间规范化合并 `merge_ranges`、`pinyin_match_class` 及 `WordPinyinMatcher`（供设置搜索）。
   - [ ] 编写完整单元测试：全拼、简拼、混拼、输入前缀不完整音节、多音字、中英数字混合、Smart Case（`BG` vs `PDFbg`）、显式引号 `'bg`、`^prefix`、`suffix$`（含 `ga$` 负例）、`!exclude`、多词 AND、高亮字节边界与重叠合并、纯 ASCII 快速路径。

3. **当前文件夹过滤与快速跳转（`crates/core/src/filter.rs`）**
   - [ ] `filter_entries` 与 `filter_by_query` 接入 `HybridMatcher`。
   - [ ] `rank_paths` 接入 `HybridMatcher`，确保字面优先于拼音、高亮字节区间有效且有序不重叠。
   - [ ] 补充单元测试（含 `desktop.ini` 中文显示名、`Ctrl+T` 中文路径与命令拼音高亮）。

4. **整机索引与排序（`crates/core/src/index.rs`、`crates/core/src/rank.rs`）**
   - [ ] `index.rs`：`PathMatcher`、`ExactMatch`、`Piece::matches`、`Index::scan`、`Index::finish`、`Overlay::apply` 统一接入 `HybridMatcher`。
   - [ ] `rank.rs`：扩展 `MatchClass`（`PinyinContains` / `PinyinPrefix` / `PinyinExact`）并更新 `match_class`。
   - [ ] 补充单元测试：内置索引拼音查询、`xm\bg` 路径查询、`NameMatch::Exact` 与 `Similar` 无重复、`Overlay` 实时新增中文文件拼音命中、`IndexService::search_until` 逐字收窄不漏结果、`rank::match_class` 与 `rerank` 排序优先级、`frecent_hits` 拼音命中。

5. **子文件夹搜索（`crates/core/src/search.rs`）**
   - [ ] `walk_tree` 增加非 ASCII 侧轨通道发送，并在 `content:` 文件名前置过滤处接入 `HybridMatcher`。
   - [ ] `Coordinator` 增加 `non_ascii` 列表与 `pinyin_hits` 增量缓存，处理 `Start` / `Query`（含 `append` 收窄） / `Stop` / `tick` / `snapshot` 合并、去重、否定词过滤与 `exact_first` 分类。
   - [ ] 补充单元测试：子文件夹全拼/简拼/相对路径 `xm\bg`、`NameMatch::Exact` 与 `Similar` 分层不重复、否定词 `2026 !bg`、连续 `set_query` 不重扫磁盘且不漏结果、`bg content:invoice` 组合查询。

6. **App 层集成与多语言文案**
   - [ ] `crates/app/src/workspace_settings_search.rs`：接入 `arke_core::pinyin::WordPinyinMatcher` 并补充中/英/拼音单元测试（标题优先于描述）。
   - [ ] `crates/app/locales/app.yml`：更新 7 语种 `settings.search_use_everything_desc`。
   - [ ] `crates/app/src/everything_query.rs`：补充单测验证当 Everything 返回中文候选时 `post_filter` 通过 `PathMatcher` 支持拼音匹配与高亮，同时验证透传查询串不变。

7. **文档与质量验证**
   - [ ] 检查 `.trellis/spec/` 相关规范（如 `everything-search.md`、`arke-core/backend/directory-structure.md`），若有需要同步更新（Phase 3.3）。
   - [ ] 运行全量验证命令，确认全部通过。

## 验证命令

```bash
cargo fmt --all -- --check
cargo lint
cargo nextest run -p arke-core
cargo nextest run -p arke-app
```
若本机已安装 `cargo-deny` / `cargo-shear` / `typos`：
```bash
cargo deny check
```

## 风险点与回滚点

- **风险点 1（`crates/core/src/search.rs` 并发与去重）**：`nucleo` 异步线程与非 ASCII 侧轨并行处理，需保证 `Cmd::Stop` / `Cmd::Start` 切换时清空旧侧轨数据与通道，且 `snapshot` 中按 `Arc::as_ptr`（或 `rel`）去重避免同一文件出现两次。
- **风险点 2（`crates/core/src/index.rs` 性能与借用）**：确保 `HybridMatcher` 在名称池并行首遍中以 `&HybridMatcher` 共享（不在循环内重建 `IbMatcher`），纯 ASCII 名称走快速路径不触碰拼音逻辑。
- **风险点 3（`clippy::pedantic` + workspace lints）**：新代码须遵守 `missing_docs`、`unwrap_used`、`parking_lot`、`allow_attributes_without_reason` 等全部工作区 lint。
- **回滚点**：单任务代码与依赖独立，无持久化格式变更，可直接 `git revert` / 丢弃分支变更无残留。

## 启动前检查（Pre-`task.py start`）

- [x] `prd.md` 已通过收敛检查（无待决开放问题、无重复段落、验收标准可测试）
- [x] `design.md` 与 `implement.md` 已完成
- [x] `implement.jsonl` 与 `check.jsonl` 已配置真实规范文档条目
- [ ] 等待用户审阅并明确批准最终规划方案（含新增依赖 `ib-matcher`）后执行 `task.py start`
