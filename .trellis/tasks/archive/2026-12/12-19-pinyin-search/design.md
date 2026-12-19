# 技术方案设计：搜索功能支持拼音搜索中文

## 1. 架构与边界

### 1.1 依赖选型与封装边界
- **新增依赖**：在工作区 `Cargo.toml` 及 `crates/core/Cargo.toml` 中引入纯 Rust 依赖：
  ```toml
  ib-matcher = { version = "0.4", default-features = false, features = ["std", "perf", "pinyin"] }
  ```
  - **选型理由**：
    1. MIT 许可，通过 `deny.toml` 许可白名单，与 AGPL-3.0-only 兼容（同期记录于 `THIRD_PARTY_NOTICES.md`）。
    2. 相比 `ib-pinyin`（薄封装层），直接使用其底层 `ib-matcher` 可少一层依赖、通过 `default-features = false` 剔除日语罗马音词典与正则/glob 模块以控制二进制体积。
    3. `IbMatcher<'static, str>` 在构建后**不借用 pattern 生命周期**（仅借用 `&'static PinyinData`），天然实现 `'static + Send + Sync`，可直接存入 `PathMatcher`、`Index` 并发扫描以及 `SearchService::Coordinator`，零生命周期传染。
    4. 原生支持全拼 + 首字母简拼 + 混拼 + 多音字 + 尾部不完整音节前缀匹配（`is_pattern_partial`）+ UTF-8 字节范围返回（`Match::range()`）+ 智能大小写（`pinyin_case_insensitive(false)`）。
  - **封装边界**：`ib-matcher` 仅由 `arke-core` 依赖；`arke-app` 不直接依赖 `ib-matcher`，统一通过 `arke_core::pinyin` / `filter` / `index` / `search` / `rank` 提供的接口调用。

### 1.2 模块职责划分
| 模块 | 职责 | 变更性质 |
|---|---|---|
| `crates/core/src/pinyin.rs` | **新建**：全局只读 `PinyinData` 单例、单/多词混合匹配器 `HybridMatcher`（统一封装 `nucleo` + `IbMatcher`）、词级拼音子串匹配函数（供设置搜索）与匹配等级判断辅助 | 新增 |
| `crates/core/src/lib.rs` | 注册 `pub mod pinyin;` | 微调 |
| `crates/core/src/filter.rs` | `filter_entries` / `filter_by_query` / `rank_paths` 接入 `HybridMatcher`，保留 `PathMatch` 与 UTF-8 高亮契约 | 修改 |
| `crates/core/src/search.rs` | `SearchService` 引入非 ASCII 侧轨增量拼音匹配 + `snapshot` 合并去重与否定词过滤 + `content:` 前置文件名过滤接入 `HybridMatcher` | 修改 |
| `crates/core/src/index.rs` | `PathMatcher`、`Piece::matches`、`Index::scan`、`Index::finish`、`Overlay::apply` 接入 `HybridMatcher`；保持 `ARKEIDX7` 格式与 `Needle::may_match` 不变 | 修改 |
| `crates/core/src/rank.rs` | `MatchClass` 扩展 `PinyinContains` / `PinyinPrefix` / `PinyinExact` 三个等级，更新 `match_class` | 修改 |
| `crates/app/src/workspace_settings_search.rs` | `matches` 接入 `arke_core::pinyin::matches_all_words`，保持标题优先与中英双语匹配 | 修改 |
| `crates/app/locales/app.yml` | 更新 7 语种 `settings.search_use_everything_desc` 提示 | 修改 |
| `Cargo.toml` / `crates/core/Cargo.toml` / `THIRD_PARTY_NOTICES.md` | 声明并记录 `ib-matcher` 依赖及许可说明 | 修改 |

---

## 2. 核心设计：`crates/core/src/pinyin.rs`

### 2.1 全局词典单例
```rust
fn pinyin_data() -> &'static PinyinData {
    static DATA: OnceLock<PinyinData> = OnceLock::new();
    DATA.get_or_init(|| PinyinData::new(PinyinNotation::Ascii | PinyinNotation::AsciiFirstLetter))
}
```
- 懒加载：用户从未执行拼音Eligible查询时不初始化。
- 只读无锁：`OnceLock` 发布后多线程并发读取零锁竞争，遵循不使用 `std::sync::Mutex` 的项目规范。

### 2.2 `HybridMatcher` 词法与匹配契约
输入：`(raw_text: &str, mode: NameMatch, match_paths: bool)`。

1. **分词与标记解析**（与 `nucleo::pattern::Pattern` / `index_query.rs` 对齐）：
   - 按空白分割每个 token（支持 `\` 转义前导特殊字符）。
   - 解析顺序：
     - 前导 `!` → `negated = true`
     - 前导 `'` → `literal_only = true`（用户显式要求纯字面子串，禁用拼音）
     - 前导 `^` → `prefix = true`
     - 尾部 `$` → `suffix = true`
   - 剩余主体 `core` 为空时跳过该无效标记词。

2. **拼音资格判断 (`is_pinyin_eligible`)**：
   - `!literal_only && !core.is_empty() && core.bytes().any(|b| b.is_ascii_lowercase())`
   - 含义：纯中文、纯数字、纯符号、全大写（如 `BG`、`README`）或显式 `'term` 均不构建 `IbMatcher`，零额外开销。
   - 构建 `IbMatcher` 配置：
     - `let has_upper = core.chars().any(char::is_uppercase);`
     - `case_insensitive(!has_upper)`（与 `nucleo` Smart Case 一致：无大写时 ASCII 大小写不敏感；有大写时字面部分区分大小写）
     - `pinyin(PinyinMatchConfig::builder(PinyinNotation::Ascii | PinyinNotation::AsciiFirstLetter).data(pinyin_data()).case_insensitive(false).build())`（大写字母永不匹配拼音）
     - `is_pattern_partial(!suffix)`（非 `$` 结尾时允许尾部不完整音节如 `baoga` → `报告`，保证增量收窄单调；`$` 结尾时要求完整音节结尾，防止 `ga$` 误命中 `工作报告`）

3. **快速路径与双引擎判定（单次 `score` / `indices`）**：
   - 保留一份完整 `nucleo::pattern::Pattern`（与改造前完全一致的 `exact_text`/`fuzzy_text`），用于**全字面快速路径**：
     - 如果 `!self.has_pinyin`（没有任何具备拼音资格的词）：直接走 `nucleo` 完整 `Pattern`，行为与性能与改造前 100% 等价。
     - 如果 `haystack.is_ascii()`（纯 ASCII 文件名，占比最高）：拼音绝不可能命中任何词，直接走 `nucleo` 完整 `Pattern`，零拼音开销！
   - 当 `self.has_pinyin && !haystack.is_ascii()` 时，走**逐词混合判定**：
     - **否定词检查（`negated == true`）**：若任意否定词通过其单字面 `nucleo` Pattern **或** 其 `IbMatcher` 匹配 `haystack`，立即返回 `None`（排除）。
     - **肯定词检查（`negated == false`）**：所有肯定词均须匹配：
       - 先尝试该词对应的单字面 `nucleo` Pattern：若命中，记录字面得分及（需要高亮时的）字节范围。
       - 否则尝试该词的 `IbMatcher`：
         - `prefix && suffix`：`test(haystack)` 命中且 `m.end() == haystack.len()`
         - `prefix`：`test(haystack)` 命中（`m.start() == 0`）
         - `suffix`：从各字符边界尝试 `test(&haystack[pos..])` 是否到达 `haystack.len()`（取最短/最靠后的合法匹配，文件名通常很短，且仅 `$` 查询触发）
         - 常规：`find(haystack)` 命中
       - 若任一肯定词字面和拼音均未命中，立即返回 `None`。
     - **综合评分与高亮**：
       - 若所有肯定词均由字面命中（且没有因否定词改变结果）：直接沿用完整 `nucleo` 得分与字面高亮（保证现有排序测试 100% 不变）。
       - 若存在拼音命中：
         - 高亮：合并所有肯定词的字面字节范围与拼音 `m.range()`，排序并合并相邻/重叠区间（保证所有边界 `is_char_boundary` 且严格递增不重叠）。
         - 分数：按匹配字节占比、起始位置加分（位于开头或路径分隔符/标点后加分）、匹配长度计算确定性 `u32` 分数，并压低至同长度字面分之下（避免在 `rank_paths` / `search.rs` 中压过字面命中）。

### 2.3 `ExactMatch` 与 `NameMatch::Similar` 契约
- `NameMatch::Exact`：使用 `HybridMatcher::new(text, NameMatch::Exact, ...)` → 命中“字面子串 OR 连续拼音”。
- `NameMatch::Similar`：使用 `HybridMatcher::new(text, NameMatch::Similar, ...)` → 命中“字面模糊 OR 连续拼音”，**同时**用 `Exact` 对应的 `HybridMatcher` 排除所有已在 `Exact` 中命中的条目。
- 结果：
  - `baogao` / `bg` 在 `Exact` 直接命中 `报告.docx`；
  - `Similar` 不会重复列出 `报告.docx`，只补充真正的散落模糊英文命中（如 `b_a_o_g_a_o.txt`）；
  - 满足 `exact ⊆ fuzzy`，完全保持 `IndexService` 增量收窄的不变量。

---

## 3. 各搜索链路的数据流与边界

### 3.1 `crates/core/src/filter.rs`（`Scope::Here` 与 `Ctrl+T` / `Ctrl+Shift+P`）
- `filter_entries` / `filter_by_query`：构建 `HybridMatcher::new(query, NameMatch::Any, false)`，对每个 `entry.shown_name()` 调用 `score`；保持原始排序不变。
- `rank_paths(candidates, query)`：构建 `HybridMatcher::new(query, NameMatch::Any, true)`，获取 `(score, is_pinyin, highlights)`：
  - 排序键：`(!is_pinyin, score, Reverse(index))` —— 字面匹配始终排在拼音匹配之前，同类别按分数降序、平局保留输入顺序（最近使用优先）。
  - 返回的 `PathMatch.highlights` 已合并排序且保证 UTF-8 字符边界安全。

### 3.2 `crates/core/src/search.rs`（`Scope::Subfolders`）
- **核心架构（双轨混合，保留 `nucleo` 异步流式性能）**：
  - `walk_tree` 推送每个 `Arc<SearchHit>` 到 `nucleo`；仅当 `!hit.rel.is_ascii()` 时，额外发送 `Arc::clone(&hit)` 到 `Active` 的非 ASCII 接收通道（`flume::Receiver<Arc<SearchHit>>`）。
  - `Coordinator` 持有 `non_ascii: Vec<Arc<SearchHit>>`（仅保存有非 ASCII 字符的条目引用，纯英文目录为空）和 `pinyin_hits: Vec<(u32, Arc<SearchHit>)>`（当前查询命中的拼音条目缓存）：
    - **遍历期间（每次 `tick`）**：从通道 drain 新到达的非 ASCII 条目追加到 `non_ascii`，若当前查询具备拼音资格，仅对**新到达条目**增量运行 `HybridMatcher` 并追加至 `pinyin_hits`（避免每 60ms 全量重扫）。
    - **查询变更（`Cmd::Query`）**：
      - 若同过滤条件且属于 `append` 收窄（且不含新否定词干扰）：仅在现有 `pinyin_hits` 中过滤重算；
      - 否则若查询具备拼音资格，对 `non_ascii` 重扫一次（`non_ascii.len() >= 4096` 时借用 `rayon-core` 或直接顺序扫，几万条仅需数毫秒）。
    - **`snapshot()` 合并**：
      1. 从 `nucleo` 取回字面/模糊候选；若查询含拼音否定词（如 `2026 !bg`），用 `HybridMatcher::is_excluded_by_pinyin` 过滤掉被拼音排除的非 ASCII 条目。
      2. 若查询具备拼音资格，将 `pinyin_hits` 中未出现在 `nucleo` 命中里的条目合入（按 `Arc::as_ptr` / `rel` 去重），保留字面命中在前、拼音命中按分排序。
      3. `NameMatch::Similar` 模式下，`exact_first` 使用 `HybridMatcher(..., NameMatch::Exact, ...)` 划分主结果与 `similar` 计数，确保拼音命中归入主结果而非 `similar`。
  - **`content:` + 文件名前置过滤**（`walk_tree` 第 619 行）：用 `HybridMatcher` 替换原 `nucleo::Pattern`，使 `bg content:invoice` 同样会打开 `报告.docx` 检索正文。

### 3.3 `crates/core/src/index.rs`（`Scope::Computer` 内置索引 + `Overlay` + `PathMatcher`）
- `Needle::may_match`：保持现状（`MASK_NON_ASCII` 已确保所有含中文名称放行，所有纯 ASCII 名称走位图剪枝）。
- `Piece::matches`（去重名称池并行首遍扫描）：`HybridMatcher` 为 `Send + Sync`，直接跨线程共享引用，对通过 `Needle` 的名称调用 `score`（含 `Exact` 排除）。
- `Index::scan`（收窄扫描 `within`）：同步替换为 `HybridMatcher`。
- `Index::finish`（目录部分匹配 `dir_pattern`、精确目录排除、高亮计算）：同步替换为 `HybridMatcher`。
- `Overlay::apply` & `PathMatcher`：同步替换为 `HybridMatcher`，覆盖实时增量变更、网络共享索引、访问历史 `frecent_hits` 及 Everything 后筛。
- `ARKEIDX7` 磁盘格式与版本号**完全不变**。

### 3.4 `crates/core/src/rank.rs`
- 扩展 `MatchClass`（保持 `Ord` 从低到高）：
  ```rust
  pub enum MatchClass {
      Fuzzy,
      PinyinContains,
      PinyinPrefix,
      PinyinExact,
      Contains,
      Prefix,
      Exact,
  }
  ```
- `match_class(name, name_query)`：
  1. 先按现有字面逻辑判断 `Exact` / `Prefix` / `Contains`（纯 ASCII 文件直接在此返回，零拼音调用）。
  2. 若字面未全匹配且 `!name.is_ascii()`，使用 `pinyin::pinyin_match_class(name, &atoms)` 判断：
     - 所有肯定词均通过字面或拼音匹配时：
       - 去扩展名 `stem`（或完整 `name`）被拼成整体完全匹配 → `PinyinExact`
       - 首个词从字节 0 匹配 → `PinyinPrefix`
       - 否则 → `PinyinContains`
     - 否则 → `Fuzzy`。

### 3.5 `crates/app/src/workspace_settings_search.rs`
- 在 `arke_core::pinyin` 提供 `pub fn matches_all_words(text: &str, words: &[&str]) -> bool`（或构建一次 `WordPinyinMatcher` 复用）：
  - 对每个空白分词 `w`：先做大小写不敏感子串检查（或在 `texts` 中检查当前语言与英文译文），未命中且 `!text.is_ascii()` 且 `w` 具备拼音资格时用 `IbMatcher::is_match(text)` 判定。
  - 保留原有“标题命中优先于描述命中”和“每页去重”逻辑不变。

### 3.6 `crates/app/locales/app.yml`
- 更新 7 种语言的 `settings.search_use_everything_desc`，补充原生 Everything 不支持拼音搜索中文、如需整机拼音搜索可关闭此项改用内置索引的简短说明。

---

## 4. 静态数据流与异常路径检查

| 阶段 | 检查项 | 处理方式 |
|---|---|---|
| 入口 | 空查询 / 全空白 / 孤立标记 (`!`, `^`, `$`, `'`) | 返回空/不触发拼音，不 panic |
| 核心逻辑 | 多音字（如 `银行` `yinhang` / `行业` `hangye`、`重庆` `chongqing` / `重要` `zhongyao`） | `ib-matcher` 内置多音字表全覆盖 |
| 核心逻辑 | 尾部不完整音节输入过程（`b`→`ba`→`bao`→`baog`→`baoga`→`baogao`） | `is_pattern_partial(true)` 全程命中，保证 `IndexService` 与 `SearchService` 收窄单调 |
| 边界路径 | `suffix$` 锚定（`gao$` vs `ga$`） | `$` 词构建 `is_pattern_partial(false)`，仅完整音节贴合字符串末尾才命中 |
| 边界路径 | 混合否定词（`2026 !bg`） | `filter.rs`、`index.rs`、`search.rs`（含 `nucleo` 出口后筛）统一排除 |
| 边界路径 | 非法/重叠高亮字节偏移 | `merge_ranges` 强制排序、去重、合并重叠区间并校验在 `0..=text.len()` 字符边界 |
| 边界路径 | 大写字母与显式引号（`BG`、`'bg`） | 不触发拼音，作为纯字面逃生口 |
| 兼容性 | 旧 `index.bin` 缓存文件 | `ARKEIDX7` 未改，平滑复用无需重建 |
| 异常/并发 | 取消令牌 `AtomicBool`、多线程并发读 `PinyinData` | `OnceLock` 只读共享无锁；取消检查路径保持原样 |

---

## 5. 权衡与回滚策略

- **为何不在索引中预存拼音字符串**：预存拼音会破坏 `ARKEIDX7`、导致多音字组合膨胀并使 `index.bin` 内存/磁盘翻倍；利用现有 `MASK_NON_ASCII` 位图 + 去重名称池首遍匹配，查询时实时匹配非 ASCII 名称兼顾零存储开销与毫秒级响应。
- **回滚点**：所有拼音逻辑高度收敛在 `crates/core/src/pinyin.rs` 及极少数调用点；如需回滚，仅需撤回本任务提交，不涉及持久化配置或索引文件格式迁移。
