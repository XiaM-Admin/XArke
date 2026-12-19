//! 中文名称的拼音匹配：全拼、首字母简拼、混拼与多音字。
//!
//! 用户在文件搜索框、快速跳转/命令面板、整机搜索与设置搜索里不必切换输入法：输入
//! `baogao`、`bg`、`baog` 都能找到 `报告.docx`。
//!
//! 设计要点：
//! - [`HybridMatcher`] 保留与改造前完全一致的 `nucleo` 字面 [`Pattern`]：查询里没有任何具备
//!   拼音资格的词语、或者被匹配的名称是纯 ASCII 时直接走字面快速路径，行为、分数与开销都不变。
//! - 名称含非 ASCII 字符且查询含具备拼音资格的词语时，逐词判定「字面命中 OR 连续拼音命中」。
//!   若所有肯定词都字面命中，仍沿用完整字面 pattern 的分数与高亮；只要有词靠拼音命中，
//!   就按匹配覆盖比例、起始位置与输入长度给出确定性的低分（低于同长度字面匹配）。
//! - 词典是只读全局 [`OnceLock`]：只在第一次真正需要拼音匹配时初始化，多线程共享无锁。

use std::borrow::Cow;
use std::ops::Range;
use std::sync::OnceLock;

use ib_matcher::matcher::{IbMatcher, PinyinMatchConfig};
use ib_matcher::pinyin::{PinyinData, PinyinNotation};
use nucleo::pattern::{CaseMatching, Normalization, Pattern};
use nucleo::{Config, Matcher, Utf32Str};

use crate::filter::char_ranges_to_bytes;
use crate::index_query::{NameMatch, exact_text, fuzzy_text};
use crate::rank::MatchClass;

/// 使用的拼音编码方案：全拼（`baogao`）与首字母简拼（`bg`）。
const fn notations() -> PinyinNotation {
    PinyinNotation::from_bits_truncate(
        PinyinNotation::Ascii.bits() | PinyinNotation::AsciiFirstLetter.bits(),
    )
}

/// 全局只读拼音词典（懒加载，首次使用时初始化）。
fn pinyin_data() -> &'static PinyinData {
    static DATA: OnceLock<PinyinData> = OnceLock::new();
    DATA.get_or_init(|| PinyinData::new(notations()))
}

/// 拼音匹配配置：全拼 + 首字母简拼；拼音始终区分大小写（大写字母永不匹配拼音）。
fn pinyin_config() -> PinyinMatchConfig<'static> {
    PinyinMatchConfig::builder(notations())
        .data(pinyin_data())
        .case_insensitive(false)
        .build()
}

/// [`HybridMatcher`] 的每线程临时缓冲：nucleo 的 matcher、字符缓冲与字符下标。
///
/// 单独放在调用线程里，使 [`HybridMatcher`] 本身保持 `Sync`，可在并行名称池扫描中跨线程共享。
pub struct MatchScratch {
    matcher: Matcher,
    buf: Vec<char>,
    indices: Vec<u32>,
}

impl MatchScratch {
    /// 路径匹配配置的缓冲（`nucleo::Config::DEFAULT.match_paths()`），整机索引与快速跳转使用。
    #[must_use]
    pub fn new() -> Self {
        Self::with_matcher(Matcher::new(Config::DEFAULT.match_paths()))
    }

    /// 普通匹配配置的缓冲（`nucleo::Matcher::default()`），当前文件夹过滤与子文件夹搜索使用。
    #[must_use]
    pub fn plain() -> Self {
        Self::with_matcher(Matcher::default())
    }

    const fn with_matcher(matcher: Matcher) -> Self {
        Self {
            matcher,
            buf: Vec::new(),
            indices: Vec::new(),
        }
    }
}

impl Default for MatchScratch {
    fn default() -> Self {
        Self::new()
    }
}

/// 单个查询词的语法类型，解析顺序与 `nucleo::pattern::Atom::parse` 一致。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TermKind {
    /// 无标记：字面模糊（或短词子串）。
    Fuzzy,
    /// `'term`：字面子串。
    Substring,
    /// `^term`：前缀锚定。
    Prefix,
    /// `term$`：后缀锚定。
    Postfix,
    /// `^term$` 或 `'term$`：整词精确匹配。
    Exact,
}

/// 一个按空白切分、语法标记已解析的查询词。
struct ParsedTerm<'a> {
    /// 去掉标记与转义后的主体，用于拼音匹配。
    core: &'a str,
    /// 字面匹配类型。
    kind: TermKind,
    /// 前导 `!`：排除词。
    negative: bool,
    /// 前导 `'`：用户显式要求纯字面，禁用拼音。
    literal_only: bool,
}

impl<'a> ParsedTerm<'a> {
    /// 解析顺序与 `nucleo::pattern::Atom::parse` 保持一致。
    fn parse(raw: &'a str) -> Self {
        let mut atom = raw;
        let mut negative = false;
        match atom.as_bytes() {
            [b'!', ..] => {
                atom = &atom[1..];
                negative = true;
            }
            [b'\\', b'!', ..] => {
                atom = &atom[1..];
            }
            _ => {}
        }
        let mut kind = TermKind::Fuzzy;
        let mut literal_only = false;
        match atom.as_bytes() {
            [b'^', ..] => {
                atom = &atom[1..];
                kind = TermKind::Prefix;
            }
            [b'\'', ..] => {
                atom = &atom[1..];
                kind = TermKind::Substring;
                literal_only = true;
            }
            [b'\\', b'^' | b'\'', ..] => {
                atom = &atom[1..];
            }
            _ => {}
        }
        match atom.as_bytes() {
            [.., b'\\', b'$'] => {
                atom = &atom[..atom.len() - 1];
            }
            [.., b'$'] => {
                kind = if kind == TermKind::Fuzzy {
                    TermKind::Postfix
                } else {
                    TermKind::Exact
                };
                atom = &atom[..atom.len() - 1];
            }
            _ => {}
        }
        if negative && kind == TermKind::Fuzzy {
            kind = TermKind::Substring;
        }
        Self {
            core: atom,
            kind,
            negative,
            literal_only,
        }
    }

    /// 是否具备拼音资格：非显式字面、主体非空、且含小写 ASCII 字母。
    fn is_pinyin_eligible(&self) -> bool {
        !self.literal_only
            && !self.core.is_empty()
            && self.core.bytes().any(|b| b.is_ascii_lowercase())
    }

    /// 是否要求从开头匹配（`^term` / `^term$`）。
    const fn prefix_anchored(&self) -> bool {
        matches!(self.kind, TermKind::Prefix | TermKind::Exact)
    }

    /// 是否要求匹配到末尾（`term$` / `^term$`）。
    const fn suffix_anchored(&self) -> bool {
        matches!(self.kind, TermKind::Postfix | TermKind::Exact)
    }
}

/// 按 `nucleo::pattern::Pattern::parse` 的规则切分词：空格分隔，`\` 转义的空格不切分。
fn split_terms(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut saw_backslash = false;
    for (at, ch) in text.char_indices() {
        let split = ch == ' ' && !saw_backslash;
        if split {
            if start < at {
                out.push(&text[start..at]);
            }
            start = at + 1;
        }
        saw_backslash = ch == '\\';
    }
    if start < text.len() {
        out.push(&text[start..]);
    }
    out
}

/// 与 `index_query::is_plain` 相同：没有自身标记（`!` `^` `'` `$` 或转义）的普通词。
fn is_plain_term(term: &str) -> bool {
    !term.starts_with(['!', '^', '\'', '\\']) && !term.ends_with('$')
}

/// 单个词在字面 pattern 里的形式（与 `exact_text` / `fuzzy_text` 的逐词规则一致）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LiteralForm {
    /// 原样。
    Raw,
    /// 普通词变为子串词（`exact_text`）。
    Exact,
    /// 1-2 字符的普通 ASCII 词变为子串词（`fuzzy_text`）。
    FuzzyShort,
}

impl LiteralForm {
    /// 把原始查询词转成字面 pattern 里的词。
    fn transform(self, raw: &str) -> String {
        let quote = match self {
            Self::Raw => false,
            Self::Exact => is_plain_term(raw),
            Self::FuzzyShort => is_plain_term(raw) && raw.is_ascii() && raw.len() <= 2,
        };
        if quote {
            format!("'{raw}")
        } else {
            raw.to_owned()
        }
    }
}

/// 单个词的单字面 pattern：清除否定标记，使 `score` 返回 `Some` 表示该词字面命中。
fn positive_literal_pattern(term: &str) -> Pattern {
    let mut pattern = Pattern::parse(term, CaseMatching::Smart, Normalization::Smart);
    for atom in &mut pattern.atoms {
        atom.negative = false;
    }
    pattern
}

/// 为具备拼音资格的查询词构建 `IbMatcher`。
///
/// - 智能大小写：无大写时字面部分不区分大小写；拼音始终区分大小写。
/// - 前缀/后缀锚定直接使用 builder 的 `starts_with` / `ends_with`。
/// - 非后缀词启用 `is_pattern_partial`，允许尾部不完整音节（`baoga` → `报告`）；`$` 词要求
///   完整音节贴合末尾（`ga$` 不误命中 `工作报告`）。
fn build_ib_matcher(term: &ParsedTerm<'_>, normalize_paths: bool) -> IbMatcher<'static, str> {
    let has_upper = term.core.chars().any(char::is_uppercase);
    let suffix = term.suffix_anchored();
    let prefix = term.prefix_anchored();
    let core: Cow<'_, str> = if normalize_paths && term.core.contains('\\') {
        Cow::Owned(term.core.replace('\\', "/"))
    } else {
        Cow::Borrowed(term.core)
    };
    IbMatcher::builder(&*core)
        .case_insensitive(!has_upper)
        .is_pattern_partial(!suffix)
        .starts_with(prefix)
        .ends_with(suffix)
        .pinyin(pinyin_config())
        .build()
}

/// 一个查询词：单字面 pattern 与可选拼音 matcher。
struct Token {
    /// 单字面 pattern（否定标记已清除）。
    literal: Pattern,
    /// 拼音 matcher，仅具备拼音资格的词才有。
    pinyin: Option<IbMatcher<'static, str>>,
    /// 是否为 `!` 排除词。
    negative: bool,
    /// 是否锚定到末尾（`term$` / `^term$`）：拼音匹配可对去扩展名的主干再试一次。
    suffix_anchored: bool,
    /// 拼音主体字符数（用于拼音分数）。
    core_chars: usize,
}

/// 一次混合匹配的结果：分数、是否用到拼音、字节高亮区间。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MatchHit {
    /// 匹配分数，越高越靠前；拼音命中低于同长度字面命中。
    pub score: u32,
    /// 是否至少有一个肯定词靠拼音命中。
    pub pinyin: bool,
    /// 合并、排序并按字符边界校验后的字节区间。
    pub highlights: Vec<Range<usize>>,
}

/// 统一封装 nucleo 字面匹配与 ib-matcher 拼音匹配的混合匹配器。
///
/// 构建后不可变且 `Send + Sync`，可跨线程共享；匹配时的临时缓冲由调用线程通过
/// [`MatchScratch`] 传入。
pub struct HybridMatcher {
    /// 完整字面 pattern：与引入拼音前完全一致。
    literal: Pattern,
    /// 逐词信息。
    tokens: Vec<Token>,
    /// 是否有任意词（含否定词）能匹配拼音。
    has_pinyin: bool,
    /// 是否有否定词能匹配拼音（`!bg`）。
    has_pinyin_negation: bool,
    /// 查询文本含路径分隔符且调用方按路径模式匹配时，拼音 haystack 统一 `\` → `/`。
    normalize_paths: bool,
}

impl HybridMatcher {
    /// 按查询原文与名称匹配模式构建。
    ///
    /// `mode` 决定字面 pattern 的转换方式（与改造前一致）：[`NameMatch::Any`] 原样，
    /// [`NameMatch::Exact`] 用 `exact_text`，[`NameMatch::Similar`] 用 `fuzzy_text`。
    /// `match_paths` 为 true 时，若查询含 `\` 或 `/`，拼音匹配会把路径分隔符归一化为 `/`。
    #[must_use]
    pub fn new(raw_text: &str, mode: NameMatch, match_paths: bool) -> Self {
        let (form, literal_text) = match mode {
            NameMatch::Any => (LiteralForm::Raw, raw_text.to_owned()),
            NameMatch::Exact => (LiteralForm::Exact, exact_text(raw_text)),
            NameMatch::Similar => (LiteralForm::FuzzyShort, fuzzy_text(raw_text)),
        };
        Self::build(raw_text, &literal_text, form, match_paths)
    }

    /// 索引名称部分的匹配器：`Any`/`Similar` 与旧 `name_pattern` 一样使用 `fuzzy_text`。
    #[must_use]
    pub(crate) fn for_index_name(name_part: &str, names: NameMatch) -> Self {
        let (form, literal_text) = match names {
            NameMatch::Exact => (LiteralForm::Exact, exact_text(name_part)),
            NameMatch::Any | NameMatch::Similar => (LiteralForm::FuzzyShort, fuzzy_text(name_part)),
        };
        Self::build(name_part, &literal_text, form, false)
    }

    /// 索引目录部分的匹配器：`Exact` 用 `exact_text`，其余原样模糊（与旧 `dir_pattern` 一致）。
    #[must_use]
    pub(crate) fn for_index_dir(dir_part: &str, names: NameMatch) -> Self {
        let (form, literal_text) = match names {
            NameMatch::Exact => (LiteralForm::Exact, exact_text(dir_part)),
            NameMatch::Any | NameMatch::Similar => (LiteralForm::Raw, dir_part.to_owned()),
        };
        Self::build(dir_part, &literal_text, form, true)
    }

    fn build(raw_text: &str, literal_text: &str, form: LiteralForm, match_paths: bool) -> Self {
        let literal = Pattern::parse(literal_text, CaseMatching::Smart, Normalization::Smart);
        let normalize_paths = match_paths && raw_text.contains(['\\', '/']);
        let mut tokens = Vec::new();
        let mut has_pinyin = false;
        let mut has_pinyin_negation = false;
        for raw in split_terms(raw_text) {
            let parsed = ParsedTerm::parse(raw);
            if parsed.core.is_empty() {
                continue;
            }
            let literal_term = form.transform(raw);
            let literal = positive_literal_pattern(&literal_term);
            let pinyin = parsed
                .is_pinyin_eligible()
                .then(|| build_ib_matcher(&parsed, normalize_paths));
            has_pinyin |= pinyin.is_some();
            has_pinyin_negation |= pinyin.is_some() && parsed.negative;
            tokens.push(Token {
                literal,
                pinyin,
                negative: parsed.negative,
                suffix_anchored: parsed.suffix_anchored(),
                core_chars: parsed.core.chars().count(),
            });
        }
        Self {
            literal,
            tokens,
            has_pinyin,
            has_pinyin_negation,
            normalize_paths,
        }
    }

    /// 查询是否有任意词能匹配拼音（含 `!` 排除词）。纯中文、纯数字、纯大写或显式 `'term`
    /// 查询返回 false，此时不会触碰拼音路径。
    #[must_use]
    pub const fn has_pinyin(&self) -> bool {
        self.has_pinyin
    }

    /// 查询是否含能匹配拼音的否定词（`!bg`）。
    #[must_use]
    pub const fn has_pinyin_negation(&self) -> bool {
        self.has_pinyin_negation
    }

    /// 名称是否被某个否定词的拼音命中排除。调用前字面排除通常已由 nucleo 完成。
    #[must_use]
    pub fn is_excluded_by_pinyin(&self, haystack: &str) -> bool {
        if !self.has_pinyin_negation || haystack.is_ascii() {
            return false;
        }
        let normalized = self.normalized(haystack);
        let hay = normalized.as_ref();
        self.tokens.iter().any(|token| {
            token.negative
                && token.pinyin.as_ref().is_some_and(|pinyin| {
                    pinyin.is_match(hay)
                        || (token.suffix_anchored
                            && stem_without_extension(hay)
                                .is_some_and(|stem| pinyin.is_match(stem)))
                })
        })
    }

    /// 路径模式下把 haystack 的 `\` 归一化为 `/`（等长替换，字节区间不变）。
    fn normalized<'a>(&self, haystack: &'a str) -> Cow<'a, str> {
        if self.normalize_paths && haystack.contains('\\') {
            Cow::Owned(haystack.replace('\\', "/"))
        } else {
            Cow::Borrowed(haystack)
        }
    }

    /// 是否匹配 `haystack`。
    pub fn is_match(&self, scratch: &mut MatchScratch, haystack: &str) -> bool {
        self.evaluate(scratch, haystack, false).is_some()
    }

    /// 匹配分数；不匹配返回 `None`。
    pub fn score(&self, scratch: &mut MatchScratch, haystack: &str) -> Option<u32> {
        self.evaluate(scratch, haystack, false).map(|hit| hit.score)
    }

    /// 匹配分数以及是否需要拼音命中；不匹配返回 `None`。
    pub fn score_with_kind(&self, scratch: &mut MatchScratch, haystack: &str) -> Option<MatchHit> {
        self.evaluate(scratch, haystack, false)
    }

    /// 匹配分数与高亮字节区间；不匹配返回 `None`。
    pub fn indices(
        &self,
        scratch: &mut MatchScratch,
        haystack: &str,
    ) -> Option<(u32, Vec<Range<usize>>)> {
        self.evaluate(scratch, haystack, true)
            .map(|hit| (hit.score, hit.highlights))
    }

    /// 完整匹配结果（分数、是否拼音、字节高亮区间）；不匹配返回 `None`。
    pub fn match_hit(&self, scratch: &mut MatchScratch, haystack: &str) -> Option<MatchHit> {
        self.evaluate(scratch, haystack, true)
    }

    /// 仅走完整字面 pattern 的匹配路径。
    fn evaluate_literal(
        &self,
        scratch: &mut MatchScratch,
        haystack: &str,
        want_highlights: bool,
    ) -> Option<MatchHit> {
        let MatchScratch {
            matcher,
            buf,
            indices,
        } = scratch;
        if want_highlights {
            indices.clear();
            let score = self
                .literal
                .indices(Utf32Str::new(haystack, buf), matcher, indices)?;
            return Some(MatchHit {
                score,
                pinyin: false,
                highlights: char_ranges_to_bytes(haystack, indices),
            });
        }
        let score = self.literal.score(Utf32Str::new(haystack, buf), matcher)?;
        Some(MatchHit {
            score,
            pinyin: false,
            highlights: Vec::new(),
        })
    }

    /// 核心匹配逻辑：纯字面快速路径或逐词混合判定。
    fn evaluate(
        &self,
        scratch: &mut MatchScratch,
        haystack: &str,
        want_highlights: bool,
    ) -> Option<MatchHit> {
        // 快速路径：没有拼音词，或纯 ASCII 名称（拼音不可能命中）。
        if !self.has_pinyin || haystack.is_ascii() {
            return self.evaluate_literal(scratch, haystack, want_highlights);
        }
        // 混合路径：非 ASCII 名称且查询含拼音词，逐词判定「字面 OR 拼音」。
        let normalized = self.normalized(haystack);
        let hay = normalized.as_ref();
        let mut all_literal = true;
        let mut pinyin_chars = 0usize;
        let mut ranges: Vec<Range<usize>> = Vec::new();
        for token in &self.tokens {
            if token.negative {
                let literal_matched = token
                    .literal
                    .score(
                        Utf32Str::new(haystack, &mut scratch.buf),
                        &mut scratch.matcher,
                    )
                    .is_some();
                let pinyin_matched = !literal_matched
                    && token.pinyin.as_ref().is_some_and(|pinyin| {
                        pinyin.is_match(hay)
                            || (token.suffix_anchored
                                && stem_without_extension(hay)
                                    .is_some_and(|stem| pinyin.is_match(stem)))
                    });
                if literal_matched || pinyin_matched {
                    return None;
                }
                continue;
            }
            scratch.indices.clear();
            let literal_matched = token
                .literal
                .indices(
                    Utf32Str::new(haystack, &mut scratch.buf),
                    &mut scratch.matcher,
                    &mut scratch.indices,
                )
                .is_some();
            let pinyin_match = if literal_matched {
                None
            } else {
                token.pinyin.as_ref().and_then(|pinyin| {
                    pinyin.find(hay).or_else(|| {
                        // `bg$` behaves like the stem ending in the word (extension ignored,
                        // like `match_class` does for Exact), so `工作报告.docx` ends in `工作报告`.
                        if token.suffix_anchored {
                            stem_without_extension(hay).and_then(|stem| pinyin.find(stem))
                        } else {
                            None
                        }
                    })
                })
            };
            if !literal_matched && pinyin_match.is_none() {
                return None;
            }
            if literal_matched {
                ranges.extend(char_ranges_to_bytes(haystack, &mut scratch.indices));
            } else {
                all_literal = false;
                pinyin_chars += token.core_chars;
                if let Some(found) = pinyin_match {
                    ranges.push(found.range());
                }
            }
        }
        if all_literal {
            // 全部肯定词字面命中：沿用完整字面 pattern 的分数与高亮，保持旧排序不变。
            return self.evaluate_literal(scratch, haystack, want_highlights);
        }
        let highlights = merge_ranges(haystack, ranges);
        let score = pinyin_score(haystack, &highlights, pinyin_chars);
        Some(MatchHit {
            score,
            pinyin: true,
            highlights: if want_highlights {
                highlights
            } else {
                Vec::new()
            },
        })
    }
}

/// 路径或名称去掉最后一段的扩展名后的前缀（`工作报告.docx` → `工作报告`）。
/// 点开头的隐藏文件没有扩展名；返回的前缀与原文本字节偏移一致。
fn stem_without_extension(text: &str) -> Option<&str> {
    let segment_start = text
        .rmatch_indices(['\\', '/'])
        .next()
        .map_or(0, |(i, sep)| i + sep.len());
    let dot = text[segment_start..].rfind('.')? + segment_start;
    (dot > segment_start).then(|| &text[..dot])
}

/// 排序、去重、合并重叠或相邻区间，并丢弃越界或不落在字符边界上的区间。
///
/// 返回值严格按起点递增且互不重叠，可直接用于 UTF-8 文本高亮。
#[must_use]
pub fn merge_ranges(text: &str, mut ranges: Vec<Range<usize>>) -> Vec<Range<usize>> {
    ranges.retain(|r| {
        r.start < r.end
            && r.end <= text.len()
            && text.is_char_boundary(r.start)
            && text.is_char_boundary(r.end)
    });
    ranges.sort_unstable_by_key(|r| (r.start, r.end));
    let mut out: Vec<Range<usize>> = Vec::with_capacity(ranges.len());
    for range in ranges {
        if let Some(last) = out.last_mut()
            && range.start <= last.end
        {
            last.end = last.end.max(range.end);
            continue;
        }
        out.push(range);
    }
    out
}

/// 拼音命中的确定性分数。
///
/// 按匹配覆盖的字符数、输入拼音长度、覆盖字节占比与起始位置（开头或分隔符后）计算，
/// 系数远低于 nucleo 的字面每字符得分（16），保证同类排序稳定且不会压过同长度字面命中。
fn pinyin_score(haystack: &str, ranges: &[Range<usize>], pinyin_chars: usize) -> u32 {
    let matched_bytes: usize = ranges.iter().map(Range::len).sum();
    let matched_chars: usize = ranges
        .iter()
        .map(|r| haystack[r.clone()].chars().count())
        .sum();
    let coverage = if haystack.is_empty() {
        0
    } else {
        u32::try_from(matched_bytes * 24 / haystack.len()).unwrap_or(24)
    };
    let start_bonus = match ranges.first() {
        Some(r) if r.start == 0 => 16,
        Some(r) if starts_word(haystack, r.start) => 8,
        _ => 0,
    };
    let chars = u32::try_from(matched_chars.min(32)).unwrap_or(32);
    let typed = u32::try_from(pinyin_chars.min(64)).unwrap_or(64);
    chars * 4 + typed + coverage + start_bonus
}

/// 字节位置 `at` 前一个字符是否为分隔符（非字母数字）。
fn starts_word(text: &str, at: usize) -> bool {
    text[..at]
        .chars()
        .next_back()
        .is_some_and(|c| !c.is_alphanumeric())
}

/// 字面匹配未全中时，判断 `name` 的拼音匹配等级：
/// 全部肯定词均由字面或拼音命中后，整体匹配名称/去扩展名主干为 `PinyinExact`，
/// 首个词从开头匹配为 `PinyinPrefix`，否则为 `PinyinContains`；有词不中返回 `Fuzzy`。
#[must_use]
pub fn pinyin_match_class(name: &str, name_query: &str) -> MatchClass {
    let terms: Vec<ParsedTerm<'_>> = split_terms(name_query)
        .into_iter()
        .map(ParsedTerm::parse)
        .filter(|term| !term.negative && !term.core.is_empty())
        .collect();
    if terms.is_empty() {
        return MatchClass::Fuzzy;
    }
    let lower = name.to_lowercase();
    let mut first_starts_at_zero = false;
    for (index, term) in terms.iter().enumerate() {
        let needle = term.core.to_lowercase();
        let literal = lower.contains(&needle);
        let found = if literal {
            None
        } else if term.is_pinyin_eligible() {
            // 与 rank::match_class 一致，分类时忽略 ^/$ 锚点，只看词主体与智能大小写。
            let has_upper = term.core.chars().any(char::is_uppercase);
            IbMatcher::builder(term.core)
                .case_insensitive(!has_upper)
                .is_pattern_partial(true)
                .pinyin(pinyin_config())
                .build()
                .find(name)
        } else {
            return MatchClass::Fuzzy;
        };
        if !literal && found.is_none() {
            return MatchClass::Fuzzy;
        }
        if index == 0 {
            first_starts_at_zero = if literal {
                lower.starts_with(&needle)
            } else {
                found.is_some_and(|m| m.start() == 0)
            };
        }
    }
    if matches_whole_name(name, &lower, &terms) {
        return MatchClass::PinyinExact;
    }
    if first_starts_at_zero {
        MatchClass::PinyinPrefix
    } else {
        MatchClass::PinyinContains
    }
}

/// 所有肯定词的拼音/字面拼起来是否完整覆盖名称（或去扩展名主干）。
fn matches_whole_name(name: &str, lower: &str, terms: &[ParsedTerm<'_>]) -> bool {
    let stem = match name.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem,
        _ => name,
    };
    let lower_stem = match lower.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem,
        _ => lower,
    };
    if terms.iter().any(|t| t.literal_only) {
        return false;
    }
    let check = |joined: &str| {
        let has_upper = joined.chars().any(char::is_uppercase);
        let matcher = IbMatcher::builder(joined)
            .case_insensitive(!has_upper)
            .is_pattern_partial(false)
            .starts_with(true)
            .ends_with(true)
            .pinyin(pinyin_config())
            .build();
        matcher.is_match(stem)
            || matcher.is_match(name)
            || matcher.is_match(lower_stem)
            || matcher.is_match(lower)
    };
    let compact: String = terms.iter().map(|t| t.core).collect();
    if check(&compact) {
        return true;
    }
    if terms.len() > 1 {
        let spaced: Vec<&str> = terms.iter().map(|t| t.core).collect();
        return check(&spaced.join(" "));
    }
    false
}

/// 设置搜索用的按词匹配器：每个词先做不区分大小写的字面子串匹配，未命中且词本身具备拼音
/// 资格（仅含小写 ASCII 字母、没有大写字母）时再做拼音匹配。
pub struct WordPinyinMatcher {
    /// 每个查询词的匹配信息。
    words: Vec<WordPattern>,
}

/// 设置查询里的一个词。
struct WordPattern {
    /// 小写字面词，用于子串匹配。
    lower: String,
    /// 拼音 matcher，仅小写 ASCII 词才有。
    pinyin: Option<IbMatcher<'static, str>>,
}

impl WordPinyinMatcher {
    /// 按用户输入的原始查询词构建（智能大小写：含大写字母的词只按字面匹配）。
    #[must_use]
    pub fn new<'a>(words: impl IntoIterator<Item = &'a str>) -> Self {
        let mut out = Vec::new();
        for word in words {
            if word.is_empty() {
                continue;
            }
            let has_upper = word.chars().any(char::is_uppercase);
            let has_lower = word.bytes().any(|b| b.is_ascii_lowercase());
            let pinyin = (!has_upper && has_lower).then(|| {
                IbMatcher::builder(word)
                    .case_insensitive(true)
                    .is_pattern_partial(true)
                    .pinyin(pinyin_config())
                    .build()
            });
            out.push(WordPattern {
                lower: word.to_lowercase(),
                pinyin,
            });
        }
        Self { words: out }
    }

    /// `text`（已转小写，可包含多段文本）是否命中全部查询词（字面或拼音）。
    #[must_use]
    pub fn matches(&self, text: &str) -> bool {
        let ascii = text.is_ascii();
        self.words.iter().all(|word| {
            text.contains(&word.lower)
                || (!ascii
                    && word
                        .pinyin
                        .as_ref()
                        .is_some_and(|pinyin| pinyin.is_match(text)))
        })
    }

    /// 是否没有任何查询词。
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.words.is_empty()
    }
}

/// 便捷函数：`text` 是否按字面（不区分大小写）或拼音命中全部 `words`。
#[must_use]
pub fn matches_all_words(text: &str, words: &[&str]) -> bool {
    let lower = text.to_lowercase();
    WordPinyinMatcher::new(words.iter().copied()).matches(&lower)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(text: &str, query: &str) -> Option<MatchHit> {
        let matcher = HybridMatcher::new(query, NameMatch::Any, false);
        let mut scratch = MatchScratch::plain();
        matcher.match_hit(&mut scratch, text)
    }

    fn matches(text: &str, query: &str) -> bool {
        let matcher = HybridMatcher::new(query, NameMatch::Any, false);
        let mut scratch = MatchScratch::plain();
        matcher.is_match(&mut scratch, text)
    }

    fn exact_matches(text: &str, query: &str) -> bool {
        let matcher = HybridMatcher::new(query, NameMatch::Exact, false);
        let mut scratch = MatchScratch::plain();
        matcher.is_match(&mut scratch, text)
    }

    fn similar_matches(text: &str, query: &str) -> bool {
        let matcher = HybridMatcher::new(query, NameMatch::Similar, false);
        let mut scratch = MatchScratch::plain();
        matcher.is_match(&mut scratch, text)
    }

    #[test]
    fn full_initials_mixed_and_partial_pinyin() {
        for query in [
            "baogao", "bg", "baog", "bgao", "baoga", "b", "ba", "bao", "baogao",
        ] {
            assert!(
                matches("报告.docx", query),
                "{query} should match 报告.docx"
            );
        }
        assert!(!matches("报告.docx", "bgx"));
        assert!(!matches("其他.txt", "bg"));
        // Mixed ASCII, digits and pinyin.
        assert!(matches("2026报告.docx", "2026bg"));
        assert!(matches("2026报告.docx", "bg"));
        assert!(matches("2026报告.docx", "2026 bg"));
        assert!(matches("报告2026.docx", "bg2026"));
        assert!(matches("报告.docx", "bg.docx"));
    }

    #[test]
    fn polyphonic_characters_match_both_readings() {
        assert!(matches("银行.txt", "yinhang"));
        assert!(matches("银行.txt", "yh"));
        assert!(matches("行业.txt", "hangye"));
        assert!(matches("行业.txt", "hy"));
        assert!(matches("重要.txt", "zhongyao"));
        assert!(matches("重庆.txt", "chongqing"));
        assert!(!matches("银行.txt", "yhz"));
    }

    #[test]
    fn smart_case_and_quoted_literal_escape_hatch() {
        assert!(!matches("报告.docx", "BG"));
        assert!(!matches("报告.docx", "'bg"));
        assert!(matches("bg.docx", "'bg"));
        assert!(matches("PDF报告.docx", "PDFbg"));
        assert!(matches("PDF报告.docx", "pdfbg"));
        assert!(!matches("pdf报告.docx", "PDFbg"));
        // No lowercase ASCII letter: no pinyin path at all.
        let matcher = HybridMatcher::new("报告 2026 BG", NameMatch::Any, false);
        assert!(!matcher.has_pinyin());
        let matcher = HybridMatcher::new("'bg", NameMatch::Any, false);
        assert!(!matcher.has_pinyin());
        assert!(HybridMatcher::new("bg", NameMatch::Any, false).has_pinyin());
    }

    #[test]
    fn prefix_and_suffix_anchors() {
        assert!(matches("报告2026.docx", "^bg"));
        assert!(!matches("2026报告.docx", "^bg"));
        assert!(matches("工作报告.docx", "bg$"));
        assert!(matches("工作报告.docx", "gao$"));
        // An incomplete syllable must not satisfy a suffix anchor.
        assert!(!matches("工作报告.docx", "ga$"));
        assert!(!matches("工作报告2026.docx", "bg$"));
        assert!(matches("报告.docx", "^bg$"));
        assert!(!matches("报告2026.docx", "^bg$"));
    }

    #[test]
    fn exclusions_and_multiple_terms() {
        assert!(!matches("2026报告.docx", "2026 !bg"));
        assert!(matches("2026总结.docx", "2026 !bg"));
        assert!(!matches("2026报告.docx", "!bg"));
        assert!(matches("2026总结.docx", "!bg"));
        assert!(matches("2026报告.docx", "20 bg"));
        assert!(matches("年度报告.docx", "nd bg"));
        assert!(!matches("年度总结.docx", "nd bg"));
        let matcher = HybridMatcher::new("2026 !bg", NameMatch::Any, false);
        assert!(matcher.has_pinyin());
        assert!(matcher.has_pinyin_negation());
        assert!(matcher.is_excluded_by_pinyin("2026报告.docx"));
        assert!(!matcher.is_excluded_by_pinyin("2026总结.docx"));
        assert!(!matcher.is_excluded_by_pinyin("2026 notes.txt"));
    }

    #[test]
    fn exact_and_similar_modes() {
        // Exact: literal substring or contiguous pinyin.
        assert!(exact_matches("报告.docx", "bg"));
        assert!(exact_matches("工作报告.docx", "baogao"));
        assert!(!exact_matches("b_a_o_g.txt", "bg"));
        // Similar: literal fuzzy or contiguous pinyin; scattered ASCII letters match literally.
        assert!(similar_matches("b_a_o_g_a_o.txt", "baogao"));
        assert!(similar_matches("报告.docx", "bg"));
        assert!(!exact_matches("r_e_p_o_r_t.txt", "report"));
        assert!(similar_matches("r_e_p_o_r_t.txt", "report"));
    }

    #[test]
    fn highlights_are_char_boundary_safe_and_pinyin_hits_score_lower() {
        let found = hit("报告.docx", "bg").unwrap();
        assert!(found.pinyin);
        assert_eq!(found.highlights, vec![0..6]);
        let found = hit("工作报告.docx", "bg").unwrap();
        assert!(found.pinyin);
        assert_eq!(found.highlights, vec![6..12]);
        // A pinyin hit scores below a literal hit of the same name.
        let literal = hit("bg.docx", "bg").unwrap();
        assert!(!literal.pinyin);
        assert_eq!(literal.highlights, vec![0..2]);
        assert!(found.score < literal.score);
        let start = hit("报告.docx", "bg").unwrap();
        let later = hit("工作报告.docx", "bg").unwrap();
        assert!(
            start.score > later.score,
            "{} vs {}",
            start.score,
            later.score
        );
        // Literal matches stay literal and keep nucleo highlights.
        let literal = hit("report_报告.docx", "report").unwrap();
        assert!(!literal.pinyin);
        assert_eq!(literal.highlights, vec![0..6]);
        // Overlapping literal and pinyin ranges merge without duplication.
        let both = hit("报告.docx", "报告 bg").unwrap();
        assert_eq!(both.highlights, vec![0..6]);
        // Multi-term match highlighting.
        let found = hit("年度报告.docx", "nd bg").unwrap();
        assert!(found.pinyin);
        // Adjacent highlighted characters merge into one range.
        assert_eq!(found.highlights, vec![0..12]);
    }

    #[test]
    fn pure_ascii_names_stay_on_the_literal_fast_path() {
        let matcher = HybridMatcher::new("bg", NameMatch::Any, false);
        assert!(matcher.has_pinyin());
        let mut scratch = MatchScratch::plain();
        let found = matcher.match_hit(&mut scratch, "bg.txt").unwrap();
        assert!(!found.pinyin);
        assert_eq!(found.highlights, vec![0..2]);
        assert!(matcher.is_match(&mut scratch, "big.txt"));
        assert!(!matcher.is_match(&mut scratch, "other.txt"));
        // No pinyin terms: the literal pattern is untouched.
        let literal_only = HybridMatcher::new("'crg", NameMatch::Any, false);
        assert!(!literal_only.has_pinyin());
        assert!(literal_only.is_match(&mut scratch, "crg.toml"));
    }

    #[test]
    fn path_queries_match_chinese_folders_and_names() {
        let matcher = HybridMatcher::new(r"xm\bg", NameMatch::Any, true);
        let mut scratch = MatchScratch::new();
        assert!(matcher.is_match(&mut scratch, r"项目\报告.docx"));
        assert!(!matcher.is_match(&mut scratch, r"项目\总结.docx"));
        assert!(matcher.is_match(&mut scratch, r"项目/报告.docx"));
        let found = matcher.match_hit(&mut scratch, r"项目\报告.docx").unwrap();
        assert!(found.pinyin);
        // The matched folder, separator and file name merge into one range.
        assert_eq!(found.highlights, vec![0..13]);
    }

    #[test]
    fn merge_ranges_sorts_merges_and_validates_boundaries() {
        let text = "报告.docx";
        let merged = merge_ranges(text, vec![6..9, 0..3, 3..6, 1..2, 9..9, 20..30]);
        assert_eq!(merged, vec![0..9]);
        assert!(
            merged
                .iter()
                .all(|r| text.is_char_boundary(r.start) && text.is_char_boundary(r.end))
        );
        let merged = merge_ranges(text, vec![0..6, 6..10]);
        assert_eq!(merged, vec![0..10]);
    }

    #[test]
    fn pinyin_match_classes() {
        assert_eq!(
            pinyin_match_class("报告.docx", "bg"),
            MatchClass::PinyinExact
        );
        assert_eq!(
            pinyin_match_class("报告.docx", "baogao"),
            MatchClass::PinyinExact
        );
        assert_eq!(
            pinyin_match_class("报告2026.docx", "bg"),
            MatchClass::PinyinPrefix
        );
        assert_eq!(
            pinyin_match_class("工作报告.docx", "bg"),
            MatchClass::PinyinContains
        );
        // Anchors are ignored during ranking classification, matching rank::match_class.
        assert_eq!(
            pinyin_match_class("工作报告.docx", "bg$"),
            MatchClass::PinyinContains
        );
        assert_eq!(
            pinyin_match_class("年度 报告.docx", "nd bg"),
            MatchClass::PinyinExact
        );
        assert_eq!(pinyin_match_class("报告.docx", "BG"), MatchClass::Fuzzy);
        assert_eq!(pinyin_match_class("报告.docx", "'bg"), MatchClass::Fuzzy);
        assert_eq!(pinyin_match_class("说明.txt", "bg"), MatchClass::Fuzzy);
    }

    #[test]
    fn word_matcher_for_settings_search() {
        let text = "显示隐藏的项目\nshow hidden items";
        assert!(WordPinyinMatcher::new(["xsyc"]).matches(text));
        assert!(WordPinyinMatcher::new(["xianshi", "xm"]).matches(text));
        assert!(WordPinyinMatcher::new(["xs", "hidden"]).matches(text));
        // Partial trailing syllable keeps matching smoothly while typing in Settings search.
        for prefix in ["x", "xi", "xia", "xian", "xians", "xiansh", "xianshi"] {
            assert!(
                WordPinyinMatcher::new([prefix]).matches(text),
                "prefix {prefix} should match"
            );
        }
        assert!(!WordPinyinMatcher::new(["xs", "zz"]).matches(text));
        // Uppercase words only match literally.
        assert!(!WordPinyinMatcher::new(["XSYC"]).matches(text));
        assert!(WordPinyinMatcher::new(["SHOW"]).matches(text));
        assert!(matches_all_words("显示隐藏的项目", &["xsyc"]));
        assert!(WordPinyinMatcher::new(Vec::<&str>::new()).is_empty());
    }
}
