//! Query translation, exclusions, name matching and ranking for Everything as "this PC" search.
//!
//! [`crate::everything`] speaks to Everything and returns the items it reports; this module turns
//! Arke's [`iq::Query`] into an Everything search string for a candidate set, keeps only what
//! Arke's own index would list, and ranks it the same way:
//!
//! 1. [`translate`] (and [`search_text`] with the exclusions): filters and name terms as
//!    Everything's search syntax (`file:`, `folder:`, `ext:`, `size:`, `dm:` as a local date,
//!    `startwith:`, `endwith:`, `!`). The string is only a pre-filter: it must never drop a file
//!    the index would list, so where the two syntaxes differ ([`NameMatch`] markers, `type:`
//!    groups, unknown `xxx:` terms) the plain term stays and [`post_filter`] decides.
//! 2. [`post_filter`]: the rules Arke always applies (skipped and build folders by name, skipped
//!    drives, excluded folders, hidden items), [`iq::Query::accepts`] for the filters, and
//!    [`PathMatcher`] for the name — so `'`, `^`/`$`, `!`, `folder\name` and the exact/similar
//!    split behave exactly as with the built-in index, highlights included.
//! 3. [`search`]: one IPC query per pass (as typed, then similar when wanted), the visited items
//!    from the search history ([`arke_core::rank::frecent_hits`]), and
//!    [`arke_core::rank::merge`] — the pipeline `GlobalSearch::search` runs over the local index.
//!
//! Everything indexes every volume itself, hidden and system folders included, so the post-pass
//! is where Arke's rules apply; the search string only narrows the candidates. Background threads
//! only (an IPC query blocks).

use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

use arke_core::Fs;
use arke_core::frecency::FrecencySnapshot;
use arke_core::index::{IndexHit, PathMatcher};
use arke_core::index_query::{self as iq, Clock, Kind, NameMatch, TypeFilter};
use arke_core::rank::{RankSignals, Stat};
use arke_core::time::civil_from_days;

use crate::everything::{
    Backend, EverythingItem, LiveIpc, QueryRequest, SORT_DATE_MODIFIED_DESCENDING,
    SORT_NAME_ASCENDING,
};

/// `FILE_ATTRIBUTE_HIDDEN`: what Windows (and Everything's reply) marks a hidden item with.
const FILE_ATTRIBUTE_HIDDEN: u32 = 0x0000_0002;

/// Items one IPC query asks for: filtered and reranked down to the caller's limit afterwards,
/// generous enough that the best hits of a whole-PC search are among the candidates.
const MAX_RESULTS: u32 = 2_500;

/// Visited items at most added to one query's results (as in `GlobalSearch::search`).
const FRECENT_MAX: usize = 32;

/// The exclusions Arke's index applies, from settings.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Rules {
    /// Whole drives that aren't searched (`search_skipped_drives`).
    pub(crate) skipped_drives: Vec<PathBuf>,
    /// Folders that aren't searched, with everything in them (`search_excluded`).
    pub(crate) excluded: Vec<PathBuf>,
    /// Also drop build and package cache folders by name (`search_skip_build_dirs`).
    pub(crate) skip_build_dirs: bool,
    /// List hidden items (`show_hidden`).
    pub(crate) show_hidden: bool,
}

/// Everything's results for one query, split the way [`GlobalSearch`](crate::global_search) gives
/// them: names matching as typed, and (when looked for) names that only have the letters in
/// order.
#[derive(Debug, Default)]
pub(crate) struct SearchFound {
    /// Names that match as typed.
    pub(crate) exact: Vec<IndexHit>,
    /// Similar (fuzzy) names; `None` when they weren't looked for.
    pub(crate) similar: Option<Vec<IndexHit>>,
}

/// The Everything terms for `parsed`'s filters and name text, joined by spaces (empty when the
/// query has neither). Exclusions are added separately, see [`search_text`].
///
/// Every term is a superset of what Arke accepts: the filters are unioned where Everything would
/// intersect them (`ext:` from `ext:` and `type:` groups), and name terms keep their plain form
/// where Everything's syntax differs, so the post-pass has the last word.
pub(crate) fn translate(parsed: &iq::Query, utc_offset: i64) -> String {
    let mut terms: Vec<String> = Vec::new();
    // `folder:` only when nothing else can match: it can't be combined with `ext:` or `file:`,
    // because Everything intersects its terms while Arke's `type:folder;image` accepts either.
    let folders_only = parsed.kind == Some(Kind::Folder)
        || (parsed.kind.is_none()
            && parsed.types.len() == 1
            && parsed.types[0] == TypeFilter::Folder);
    if parsed.kind == Some(Kind::File) {
        terms.push("file:".to_owned());
    } else if folders_only {
        terms.push("folder:".to_owned());
    }
    // One `ext:` term for every extension either filter can match: Arke needs both to hold, while
    // two Everything terms would each narrow the candidates.
    let mut extensions: Vec<&str> = parsed.ext.iter().map(String::as_str).collect();
    for filter in &parsed.types {
        // Pushed one by one: `extend` compares item types exactly, and the table entries are
        // `'static` where the collected extensions borrow from `parsed`.
        for extension in filter.extensions() {
            extensions.push(extension);
        }
    }
    let mut unique: Vec<&str> = Vec::with_capacity(extensions.len());
    for extension in extensions {
        if !unique.contains(&extension) {
            unique.push(extension);
        }
    }
    if !unique.is_empty() {
        terms.push(format!("ext:{}", unique.join(";")));
    }
    match parsed.size {
        // Every size: no term, rather than one Everything might not parse.
        Some((0, u64::MAX)) | None => {}
        Some((0, hi)) => terms.push(format!("size:<={hi}")),
        Some((lo, u64::MAX)) => terms.push(format!("size:>={lo}")),
        Some((lo, hi)) => terms.push(format!("size:{lo}..{hi}")),
    }
    // Arke's modified range is `[lo, hi)` in Unix seconds. Everything reads a `dm:` date in local
    // time, at whole seconds, and `<` keeps the end exclusive, so the range goes out exactly (the
    // FILETIME numbers it documents are ignored by 1.4, which Arke also answers for).
    if let Some((lo, hi)) = parsed.modified {
        if let Some(stamp) = local_stamp(lo, utc_offset) {
            terms.push(format!("dm:>={stamp}"));
        }
        if let Some(stamp) = local_stamp(hi, utc_offset) {
            terms.push(format!("dm:<{stamp}"));
        }
    }
    for token in split_terms(&parsed.text) {
        terms.extend(name_terms(token));
    }
    terms.join(" ")
}

/// The string one Everything query sends: [`translate`]'s terms plus one quoted-folder exclusion
/// (`!"C:\Games\"`) per skipped drive and excluded folder. Those are a pre-filter only — too many
/// exclusions, subst drives or Everything's own parser can't make Arke's rules wrong, because
/// [`post_filter`] applies them again.
pub(crate) fn search_text(parsed: &iq::Query, rules: &Rules, utc_offset: i64) -> String {
    let mut terms: Vec<String> = Vec::new();
    let translated = translate(parsed, utc_offset);
    if !translated.is_empty() {
        terms.push(translated);
    }
    for root in rules.skipped_drives.iter().chain(&rules.excluded) {
        let term = excluded_folder(root);
        if !terms.contains(&term) {
            terms.push(term);
        }
    }
    terms.join(" ")
}

/// Keeps the items Arke would list and turns them into hits: the rules and exclusions first, then
/// the query's filters ([`iq::Query::accepts`]), then the name `matcher` — which is `None` when
/// the query has no name text, and then the filter-passing items keep Everything's order (newest
/// first for filters-only queries).
pub(crate) fn post_filter(
    items: Vec<EverythingItem>,
    parsed: &iq::Query,
    rules: &Rules,
    matcher: &mut Option<PathMatcher>,
) -> Vec<IndexHit> {
    let mut hits = Vec::with_capacity(items.len());
    for item in items {
        if !passes_rules(&item.path, rules) || (!rules.show_hidden && is_hidden(item.attributes)) {
            continue;
        }
        let name = item.path.file_name().map(|name| name.to_string_lossy());
        let name = name.as_deref().unwrap_or_default();
        if parsed.has_filters()
            && !parsed.accepts(name, item.is_dir, item.size, unix_secs(item.modified))
        {
            continue;
        }
        match matcher.as_mut() {
            Some(matcher) => {
                if let Some((score, highlights)) = matcher.matches(&item.path) {
                    hits.push(IndexHit::new(
                        item.path,
                        item.is_dir,
                        item.size,
                        item.modified,
                        highlights,
                        score,
                    ));
                }
            }
            None => hits.push(IndexHit::new(
                item.path,
                item.is_dir,
                item.size,
                item.modified,
                Vec::new(),
                0,
            )),
        }
    }
    hits
}

/// Search Everything for `query` and return what [`GlobalSearch`](crate::global_search) would
/// list: names as typed first, then — when `similar` asks for it or nothing matched as typed, and
/// only if the text can have similar matches ([`iq::has_similar`]) — the ones with its letters in
/// order. `content:` can't be searched here ([`iq::without_content`] drops it).
///
/// `None` when the caller cancelled, or when Everything couldn't answer; the caller then falls
/// back to Arke's own index. `history`, `signals` and `fs` feed the ranking exactly as they do
/// there.
#[allow(
    clippy::too_many_arguments,
    reason = "one argument per input of GlobalSearch::search, which this pipeline mirrors"
)]
pub(crate) fn search(
    backend: &dyn Backend,
    live: LiveIpc,
    query: &str,
    limit: usize,
    similar: bool,
    rules: &Rules,
    history: Option<&FrecencySnapshot>,
    signals: &RankSignals,
    fs: &dyn Fs,
    clock: Clock,
    cancel: &AtomicBool,
) -> Option<SearchFound> {
    let parsed = iq::Query::parse(&iq::without_content(query), clock);
    if parsed.is_empty() {
        return Some(SearchFound::default());
    }
    // Filters with no name: Everything's date order (newest first) is the order the index lists
    // them in, and the ranking leaves it alone.
    let sort = if parsed.has_filters() && parsed.text.is_empty() {
        SORT_DATE_MODIFIED_DESCENDING
    } else {
        SORT_NAME_ASCENDING
    };
    let pass = |ipc: &iq::Query, names: NameMatch| -> Option<Vec<IndexHit>> {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let text = search_text(ipc, rules, clock.utc_offset);
        if text.is_empty() {
            return Some(Vec::new());
        }
        let request = QueryRequest {
            live,
            query: text,
            max_results: MAX_RESULTS,
            sort,
        };
        let items = match backend.query(&request) {
            Ok(items) => items,
            Err(error) => {
                log::info!("Everything cannot answer a query: {error}");
                return None;
            }
        };
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let matching = iq::Query {
            names,
            ..parsed.clone()
        };
        let mut matcher = PathMatcher::new(&matching);
        let hits = post_filter(items, &parsed, rules, &mut matcher);
        // Visited items Everything's candidates didn't include (its own matching is only a
        // pre-filter): same rules, same matcher, read from disk. A query without a name part has
        // none, which `frecent_hits` returns nothing for.
        let extra = history.map_or_else(Vec::new, |history| {
            arke_core::rank::frecent_hits(
                history,
                &matching,
                rules.show_hidden,
                FRECENT_MAX,
                |path| passes_rules(path, rules),
                |path| {
                    fs.stat(path).ok().map(|entry| Stat {
                        is_dir: entry.is_dir_like(),
                        size: entry.size,
                        modified: entry.modified,
                        hidden: entry.is_hidden(),
                    })
                },
            )
        });
        Some(arke_core::rank::merge(hits, extra, &parsed, signals, limit))
    };
    let exact = pass(&parsed, NameMatch::Exact)?;
    if cancel.load(Ordering::Relaxed) {
        return None;
    }
    let wanted = (similar || exact.is_empty()) && iq::has_similar(&parsed.text);
    let similar = if wanted {
        let wildcard = wildcard_query(&parsed);
        Some(pass(&wildcard, NameMatch::Similar)?)
    } else {
        None
    };
    Some(SearchFound { exact, similar })
}

/// Whether Arke searches `path` at all: outside the skipped drives and excluded folders, and with
/// no component Arke's index never enters ([`arke_core::index::is_skipped_dir`]: the recycle bin,
/// `System Volume Information`, snapshots...), nor — with "skip build folders" — any named build
/// or package cache folder ([`arke_core::index::is_named_build_dir`]).
///
/// The sibling-dependent part of the index's build rule (`target` next to `Cargo.toml`) isn't
/// reproduced here: it would mean listing a parent folder per hit. Those folders stay listed.
fn passes_rules(path: &Path, rules: &Rules) -> bool {
    if rules
        .skipped_drives
        .iter()
        .any(|root| is_within(root, path))
        || rules.excluded.iter().any(|root| is_within(root, path))
    {
        return false;
    }
    path.components().all(|component| match component {
        // The item's own name is checked like every folder above it: `$RECYCLE.BIN` itself is as
        // unsearchable as its contents.
        Component::Normal(name) => {
            let name = name.to_string_lossy().to_lowercase();
            !(arke_core::index::is_skipped_dir(&name)
                || rules.skip_build_dirs && arke_core::index::is_named_build_dir(&name))
        }
        _ => true,
    })
}

/// Whether Everything's attributes mark the item hidden. Arke's dot-prefix rule needs a name the
/// index has; Everything only reports the attribute, so a dot-prefixed item that isn't marked
/// hidden stays listed (as in Explorer with hidden items off).
const fn is_hidden(attributes: u32) -> bool {
    attributes & FILE_ATTRIBUTE_HIDDEN != 0
}

/// `time` as Unix seconds, 0 when unknown (what [`iq::Query::accepts`] expects).
fn unix_secs(time: Option<SystemTime>) -> i64 {
    time.and_then(|time| time.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        })
}

/// `secs` (Unix seconds) as the `YYYY-MM-DDThh:mm:ss` date a `dm:` bound takes, in the local time
/// Everything reads it in. `None` when there is no bound to send: a range end of `i64::MAX`
/// (`dm:7d`), a start before the epoch (`dm:<2026-01-01`), or a date Everything has no form for.
fn local_stamp(secs: i64, utc_offset: i64) -> Option<String> {
    let local = secs.checked_add(utc_offset)?;
    let (year, month, day) = civil_from_days(local.div_euclid(86_400));
    // Everything's parser takes four digits, so times outside that range go unfiltered here (the
    // post-pass applies them anyway).
    if !(1..=9999).contains(&year) {
        return None;
    }
    let rest = local.rem_euclid(86_400);
    Some(format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}",
        rest / 3_600,
        rest / 60 % 60,
        rest % 60
    ))
}

/// The tokens of `text`, split at whitespace outside double quotes, which stay part of their
/// token. The same split [`iq::Query::parse`] made: `text` is those tokens joined by spaces, so a
/// quoted phrase has to be found again the same way.
fn split_terms(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = None;
    let mut quoted = false;
    for (at, ch) in text.char_indices() {
        if ch == '"' {
            quoted = !quoted;
        }
        if ch.is_whitespace() && !quoted {
            if let Some(s) = start.take() {
                out.push(&text[s..at]);
            }
        } else if start.is_none() {
            start = Some(at);
        }
    }
    if let Some(s) = start {
        out.push(&text[s..]);
    }
    out
}

/// Everything terms for one name token: `'` is dropped (Everything matches literals anyway), `^`
/// and `$` become the documented `startwith:` / `endwith:` functions (Everything 1.4 has no
/// marker characters), while `!` (exclude) and `folder\name` (path matching) pass through as they
/// are.
fn name_terms(token: &str) -> Vec<String> {
    // A quoted phrase stays quoted; an exclusion is Everything's own `!` syntax.
    if token.starts_with('"') || token.starts_with('!') {
        return vec![token.to_owned()];
    }
    let token = token.trim_start_matches('\'');
    if token.is_empty() {
        return Vec::new();
    }
    // A path matches the containing folder too, which Everything does for a term with a
    // separator; `startwith:`/`endwith:` would lose that.
    if token.contains(['\\', '/']) {
        return vec![token.to_owned()];
    }
    let (start, token) = match token.strip_prefix('^') {
        Some(rest) => (true, rest),
        None => (false, token),
    };
    let (end, token) = match token.strip_suffix('$') {
        Some(rest) => (true, rest),
        None => (false, token),
    };
    if token.is_empty() {
        return Vec::new();
    }
    match (start, end) {
        (true, true) => vec![format!("startwith:{token}"), format!("endwith:{token}")],
        (true, false) => vec![format!("startwith:{token}")],
        (false, true) => vec![format!("endwith:{token}")],
        (false, false) => vec![literal(token)],
    }
}

/// A term Everything reads as a literal. One with a character Everything reserves is quoted: `:`
/// names a search function (so `foo:bar`, which Arke treats as name text, would otherwise become
/// an unknown function that matches nothing), `|` and `<>` group terms.
fn literal(term: &str) -> String {
    if term.contains([':', '|', '<', '>']) && !term.contains('"') {
        format!("\"{term}\"")
    } else {
        term.to_owned()
    }
}

/// Everything's exclusion of a whole folder: the path quoted and ending in a separator
/// (`!"C:\Games\"`), which is the documented quoted-folder form.
fn excluded_folder(root: &Path) -> String {
    let path = root.to_string_lossy();
    let path = path.trim_end_matches(['\\', '/']);
    format!("!\"{path}\\\"")
}

/// Whether `path` is `root` or inside it, ignoring letter case and trailing separators (Windows
/// paths).
fn is_within(root: &Path, path: &Path) -> bool {
    let (root, path) = (path_key(root), path_key(path));
    path == root
        || path
            .strip_prefix(&root)
            .is_some_and(|rest| rest.starts_with('\\'))
}

/// Comparison key of a path: lowercase, `/` as `\`, and no trailing separator — a drive root
/// (`C:\`) becomes `C:`, so a path under it still starts with one.
fn path_key(path: &Path) -> String {
    let mut key = path.to_string_lossy().replace('/', "\\").to_lowercase();
    while key.len() > 2 && key.ends_with('\\') {
        key.pop();
    }
    key
}

/// The query the similar pass sends: the same filters and marked terms, with each plain ASCII
/// term of three or more characters expanded to an Everything wildcard (`foo` -> `*f*o*o*`), so
/// names that have its letters in order come back as candidates — the [`NameMatch::Similar`]
/// matcher then keeps the ones that really match (`rprt` finds `report`). Unchanged when no term
/// qualifies.
fn wildcard_query(parsed: &iq::Query) -> iq::Query {
    let mut expanded = false;
    let mut words: Vec<String> = Vec::new();
    for token in split_terms(&parsed.text) {
        if is_plain(token) && token.len() >= 3 && token.bytes().all(|b| b.is_ascii_alphanumeric()) {
            expanded = true;
            let mut word = String::with_capacity(token.len() * 2 + 1);
            word.push('*');
            for ch in token.chars() {
                word.push(ch);
                word.push('*');
            }
            words.push(word);
        } else {
            words.push(token.to_owned());
        }
    }
    if !expanded {
        return parsed.clone();
    }
    iq::Query {
        text: words.join(" "),
        ..parsed.clone()
    }
}

/// Whether a name term has no marks of its own (`!` `^` `'` `$`, or a `\` escaping one); the same
/// rule [`iq::exact_text`] uses to decide which terms become substring terms.
fn is_plain(term: &str) -> bool {
    !term.starts_with(['!', '^', '\'', '\\']) && !term.ends_with('$')
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::collections::VecDeque;
    use std::sync::Arc;
    use std::time::Duration;

    use arke_core::entry::{Entry, EntryKind};
    use arke_core::fake::FakeFs;
    use arke_core::frecency::Frecency;
    use arke_core::time::days_from_civil;
    use parking_lot::Mutex;

    use crate::everything::{EverythingVariant, LaunchError, Probe, QueryError};

    const OFFSET: i64 = 8 * 3600;
    /// 2026-01-01 00:00 UTC: a time every "in 2026" filter takes.
    const IN_2026: u64 = 1_767_225_600;
    /// 2025-06-01 00:00 UTC: a time no "in 2026" filter takes.
    const IN_2025: u64 = 1_748_736_000;

    /// 2026-11-08 (Sunday) 20:00, UTC+8.
    fn clock() -> Clock {
        Clock {
            now: days_from_civil(2026, 11, 8) * 86_400 - OFFSET + 20 * 3600,
            utc_offset: OFFSET,
        }
    }

    fn parse(input: &str) -> iq::Query {
        iq::Query::parse(input, clock())
    }

    fn at(seconds: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
    }

    fn item(
        path: &str,
        is_dir: bool,
        size: u64,
        modified: Option<SystemTime>,
        attributes: u32,
    ) -> EverythingItem {
        EverythingItem {
            path: PathBuf::from(path),
            is_dir,
            size,
            modified,
            attributes,
        }
    }

    /// A file Everything reports, with a size and a date no filter in these tests rejects.
    fn file(path: &str) -> EverythingItem {
        item(path, false, 1_000, Some(at(IN_2026)), 0)
    }

    /// A folder Everything reports.
    fn folder(path: &str) -> EverythingItem {
        item(path, true, 0, Some(at(IN_2026)), 0)
    }

    fn live() -> LiveIpc {
        LiveIpc {
            variant: EverythingVariant::V14,
            db_loaded: true,
        }
    }

    /// Everything stand-in: answers each query with the next programmed reply, and records what
    /// was asked.
    #[derive(Default)]
    struct FakeBackend {
        replies: Mutex<VecDeque<Result<Vec<EverythingItem>, QueryError>>>,
        sent: Mutex<Vec<QueryRequest>>,
    }

    impl FakeBackend {
        fn new(replies: impl IntoIterator<Item = Vec<EverythingItem>>) -> Self {
            Self {
                replies: Mutex::new(replies.into_iter().map(Ok).collect()),
                sent: Mutex::new(Vec::new()),
            }
        }

        fn queries(&self) -> Vec<String> {
            self.sent
                .lock()
                .iter()
                .map(|request| request.query.clone())
                .collect()
        }

        /// A backend whose query fails, as Everything does when it stops answering.
        fn failing() -> Self {
            Self {
                replies: Mutex::new(VecDeque::from([Err(QueryError::Timeout)])),
                sent: Mutex::new(Vec::new()),
            }
        }

        fn sorts(&self) -> Vec<u32> {
            self.sent
                .lock()
                .iter()
                .map(|request| request.sort)
                .collect()
        }
    }

    impl Backend for FakeBackend {
        fn probe(&self) -> Probe {
            Probe::default()
        }

        fn launch(&self, variant: EverythingVariant) -> Result<(), LaunchError> {
            Err(LaunchError::NotInstalled(variant))
        }

        fn query(&self, request: &QueryRequest) -> Result<Vec<EverythingItem>, QueryError> {
            self.sent.lock().push(request.clone());
            let reply = self.replies.lock().pop_front();
            reply.unwrap_or_else(|| Ok(Vec::new()))
        }
    }

    /// Nothing remembered (`None` history) and no ranking signals: pure query behaviour.
    fn search_with(
        backend: &FakeBackend,
        query: &str,
        limit: usize,
        similar: bool,
        rules: &Rules,
        cancel: &AtomicBool,
    ) -> Option<SearchFound> {
        search(
            backend,
            live(),
            query,
            limit,
            similar,
            rules,
            None,
            &RankSignals::default(),
            &arke_core::RealFs,
            clock(),
            cancel,
        )
    }

    fn searched(backend: &FakeBackend, query: &str, limit: usize, similar: bool) -> SearchFound {
        search_with(
            backend,
            query,
            limit,
            similar,
            &Rules::default(),
            &AtomicBool::new(false),
        )
        .unwrap()
    }

    // ───────────────────────── Translation ─────────────────────────

    #[test]
    fn translate_emits_extension_and_type_filters() {
        assert_eq!(translate(&parse("ext:pdf;docx"), OFFSET), "ext:pdf;docx");
        assert_eq!(translate(&parse("*.md"), OFFSET), "ext:md");
        assert_eq!(translate(&parse("folder:"), OFFSET), "folder:");
        assert_eq!(translate(&parse("file:"), OFFSET), "file:");
        // One `ext:` term holds the extensions of `ext:` and of every type group, deduplicated.
        let images: Vec<&str> = TypeFilter::Image.extensions().collect();
        let others: Vec<&str> = images.iter().copied().filter(|ext| *ext != "png").collect();
        assert_eq!(
            translate(&parse("ext:png type:image"), OFFSET),
            format!("ext:png;{}", others.join(";"))
        );
        // A type group is its extensions: the same source `type:` itself is checked against.
        let documents: Vec<&str> = TypeFilter::Document.extensions().collect();
        assert!(documents.contains(&"pdf") && documents.contains(&"docx"));
        assert_eq!(
            translate(&parse("type:document"), OFFSET),
            format!("ext:{}", documents.join(";"))
        );
        assert_eq!(translate(&parse("type:folder"), OFFSET), "folder:");
        // Folders among other types can't be `folder:`: Everything would intersect it away.
        assert_eq!(
            translate(&parse("type:folder;image"), OFFSET),
            format!("ext:{}", images.join(";"))
        );
    }

    #[test]
    fn translate_emits_size_forms() {
        // `size:` implies `file:` in Arke too (folders have no size in the listing), which is why
        // the kind term comes along here.
        assert_eq!(translate(&parse("size:empty"), OFFSET), "file: size:<=0");
        assert_eq!(translate(&parse("size:<1kb"), OFFSET), "file: size:<=1023");
        assert_eq!(
            translate(&parse("size:>10mb"), OFFSET),
            "file: size:>=10485761"
        );
        assert_eq!(
            translate(&parse("size:1mb..2mb"), OFFSET),
            "file: size:1048576..2097152"
        );
        assert_eq!(
            translate(&parse("size:tiny"), OFFSET),
            "file: size:1..10240"
        );
        assert_eq!(
            translate(&parse("size:gigantic"), OFFSET),
            "file: size:>=134217729"
        );
        // A universal size range adds no `size:` term, only the files-only one.
        assert_eq!(translate(&parse("size:>=0"), OFFSET), "file:");
    }

    #[test]
    fn translate_emits_modified_times_as_local_dates() {
        let bounds = |input: &str| {
            let parsed = parse(input);
            let (lo, hi) = parsed.modified.unwrap();
            (lo, hi)
        };
        let (lo, hi) = bounds("dm:today");
        // Local midnight to local midnight, in the local time Everything reads `dm:` in: the end
        // stays exclusive, so a range ending at midnight is exact.
        assert_eq!(
            translate(&parse("dm:today"), OFFSET),
            "dm:>=2026-11-08T00:00:00 dm:<2026-11-09T00:00:00"
        );
        assert_eq!(
            translate(&parse("dm:today"), 0),
            format!(
                "dm:>={} dm:<{}",
                local_stamp(lo, 0).unwrap(),
                local_stamp(hi, 0).unwrap()
            ),
            "the offset decides the date, not the instant"
        );
        // A recent period has no end: only the lower bound goes out.
        let (lo, _) = bounds("dm:7d");
        assert_eq!(
            translate(&parse("dm:7d"), OFFSET),
            format!("dm:>={}", local_stamp(lo, OFFSET).unwrap())
        );
        // `dm:<x` has no start.
        assert_eq!(
            translate(&parse("dm:<2026-01-01"), OFFSET),
            "dm:<2026-01-01T00:00:00"
        );
        // A bound Everything has no form for is left to the post-pass instead of being sent.
        assert_eq!(local_stamp(i64::MAX, OFFSET), None);
        assert_eq!(local_stamp(i64::MIN, OFFSET), None);
    }

    #[test]
    fn translate_keeps_arke_name_semantics() {
        // `'` exact, `^` prefix and `$` suffix use Everything's search functions; `!`, paths and
        // quotes pass through.
        assert_eq!(
            translate(&parse(r#"'foo ^bar baz$ !qux dir\name "due date""#), OFFSET),
            r#"foo startwith:bar endwith:baz !qux dir\name "due date""#
        );
        // An unknown `xxx:` is name text for Arke and would be a search function for Everything.
        assert_eq!(translate(&parse("foo:bar"), OFFSET), "\"foo:bar\"");
        assert_eq!(translate(&parse("  "), OFFSET), "");
    }

    #[test]
    fn search_text_adds_the_exclusions() {
        let rules = Rules {
            skipped_drives: vec![PathBuf::from(r"D:\")],
            excluded: vec![PathBuf::from(r"C:\Games")],
            skip_build_dirs: true,
            show_hidden: false,
        };
        assert_eq!(
            search_text(&parse("report"), &rules, OFFSET),
            r#"report !"D:\" !"C:\Games\""#
        );
        // Without exclusions the query stands alone.
        assert_eq!(
            search_text(&parse("report"), &Rules::default(), OFFSET),
            "report"
        );
    }

    // ───────────────────────── Post-filtering ─────────────────────────

    #[test]
    fn post_filter_always_drops_skipped_folders() {
        let items = vec![
            file(r"C:\$RECYCLE.BIN\S-1-5-21\old.txt"),
            file(r"C:\System Volume Information\tracking.log"),
            file(r"C:\backups\@GMT-2026.10.13-00.00.00\snapshot.txt"),
            folder(r"C:\backups\$Recycle.Bin"),
            file(r"C:\backups\keep.txt"),
        ];
        let hits = post_filter(items, &parse(""), &Rules::default(), &mut None);
        assert_eq!(
            hits.iter().map(|hit| hit.path.clone()).collect::<Vec<_>>(),
            [PathBuf::from(r"C:\backups\keep.txt")]
        );
    }

    #[test]
    fn post_filter_skips_build_folders_only_when_asked() {
        let items = vec![
            file(r"C:\dev\app\node_modules\pkg\index.js"),
            file(r"C:\dev\app\src\main.rs"),
        ];
        assert_eq!(
            post_filter(items.clone(), &parse(""), &Rules::default(), &mut None).len(),
            2,
            "listed without the setting"
        );
        let rules = Rules {
            skip_build_dirs: true,
            ..Rules::default()
        };
        let hits = post_filter(items, &parse(""), &rules, &mut None);
        assert_eq!(
            hits.iter().map(|hit| hit.path.clone()).collect::<Vec<_>>(),
            [PathBuf::from(r"C:\dev\app\src\main.rs")]
        );
    }

    #[test]
    fn post_filter_drops_hidden_items_unless_shown() {
        let hidden = item(
            r"C:\a\.env",
            false,
            10,
            Some(at(IN_2026)),
            FILE_ATTRIBUTE_HIDDEN,
        );
        let visible = file(r"C:\a\notes.txt");
        let hits = post_filter(
            vec![hidden.clone(), visible.clone()],
            &parse(""),
            &Rules::default(),
            &mut None,
        );
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, PathBuf::from(r"C:\a\notes.txt"));
        let shown = Rules {
            show_hidden: true,
            ..Rules::default()
        };
        assert_eq!(
            post_filter(vec![hidden, visible], &parse(""), &shown, &mut None).len(),
            2
        );
    }

    #[test]
    fn post_filter_applies_drives_and_excluded_folders() {
        let rules = Rules {
            skipped_drives: vec![PathBuf::from(r"D:\")],
            excluded: vec![PathBuf::from(r"C:\Games")],
            skip_build_dirs: false,
            show_hidden: false,
        };
        let items = vec![
            file(r"D:\backup\a.txt"),
            folder(r"D:\"),
            file(r"C:\Games\save.dat"),
            file(r"C:\Games2\keep.txt"),
            file(r"C:\docs\keep.txt"),
        ];
        let hits = post_filter(items, &parse(""), &rules, &mut None);
        assert_eq!(
            hits.iter().map(|hit| hit.path.clone()).collect::<Vec<_>>(),
            [
                PathBuf::from(r"C:\Games2\keep.txt"),
                PathBuf::from(r"C:\docs\keep.txt")
            ],
            "an excluded folder doesn't take its neighbours with it"
        );
    }

    #[test]
    fn post_filter_applies_the_query_filters() {
        let items = vec![
            item(r"C:\a\doc.pdf", false, 2_048, Some(at(IN_2026)), 0),
            item(r"C:\a\small.pdf", false, 10, Some(at(IN_2026)), 0),
            item(r"C:\a\doc.txt", false, 2_048, Some(at(IN_2026)), 0),
            item(r"C:\a\old.pdf", false, 2_048, Some(at(IN_2025)), 0),
            item(r"C:\a\undated.pdf", false, 2_048, None, 0),
        ];
        let hits = post_filter(
            items,
            &parse("ext:pdf size:>1kb dm:2026"),
            &Rules::default(),
            &mut None,
        );
        assert_eq!(
            hits.iter().map(|hit| hit.path.clone()).collect::<Vec<_>>(),
            [PathBuf::from(r"C:\a\doc.pdf")]
        );
    }

    /// The name matching (and so the exact/similar split and the highlights) is the index's own
    /// matcher: exactly what it accepts goes through.
    #[test]
    fn post_filter_matches_names_like_the_index() {
        let paths: Vec<PathBuf> = [
            r"C:\foo\foobar.txt",
            r"C:\x\reports.txt",
            r"C:\dir\name.txt",
            r"C:\dir\other.txt",
            r"C:\foo\old_foo.txt",
            r"C:\clean.txt",
        ]
        .into_iter()
        .map(PathBuf::from)
        .collect();
        for text in ["'foo", "^foo", "foo$", "!foo", r"dir\name"] {
            let parsed = parse(text);
            let query = iq::Query {
                names: NameMatch::Exact,
                ..parsed.clone()
            };
            let mut direct = PathMatcher::new(&query);
            let expected: Vec<PathBuf> = paths
                .iter()
                .filter(|path| {
                    direct
                        .as_mut()
                        .is_some_and(|matcher| matcher.matches(path).is_some())
                })
                .cloned()
                .collect();
            let mut matcher = PathMatcher::new(&query);
            let items = paths
                .iter()
                .map(|path| item(&path.to_string_lossy(), false, 1_000, Some(at(IN_2026)), 0))
                .collect();
            let got: Vec<PathBuf> = post_filter(items, &parsed, &Rules::default(), &mut matcher)
                .into_iter()
                .map(|hit| hit.path)
                .collect();
            assert_eq!(got, expected, "{text}");
        }
    }

    /// Everything's candidates are matched and highlighted by Arke's own matcher, so Chinese
    /// candidates match pinyin queries and get valid UTF-8 highlight ranges.
    #[test]
    fn post_filter_matches_chinese_candidates_by_pinyin_with_highlights() {
        let items = vec![
            file(r"C:\docs\报告.docx"),
            file(r"C:\docs\工作总结.txt"),
            file(r"C:\docs\b_g.txt"),
        ];
        let parsed = parse("bg");
        let query = iq::Query {
            names: NameMatch::Exact,
            ..parsed.clone()
        };
        let mut matcher = PathMatcher::new(&query);
        let hits = post_filter(items, &parsed, &Rules::default(), &mut matcher);
        assert_eq!(hits.len(), 1, "only the Chinese report matches bg");
        let hit = &hits[0];
        assert_eq!(hit.path, PathBuf::from(r"C:\docs\报告.docx"));
        assert!(!hit.highlights.is_empty());
        // Highlights are offsets into the file name.
        let name = hit.path.file_name().unwrap().to_string_lossy();
        let mut marked = String::new();
        for range in &hit.highlights {
            assert!(range.start < range.end && range.end <= name.len());
            assert!(name.is_char_boundary(range.start) && name.is_char_boundary(range.end));
            marked.push_str(&name[range.clone()]);
        }
        assert_eq!(marked, "报告");
    }

    /// The Everything query string is passed through as typed (no pinyin expansion sent to
    /// Everything); pinyin matching happens on its candidates in the post filter.
    #[test]
    fn search_passes_pinyin_query_to_everything_unchanged() {
        let backend = FakeBackend::new([
            vec![file(r"C:\docs\报告.docx"), file(r"C:\docs\工作总结.txt")],
            Vec::new(),
        ]);
        let found = searched(&backend, "bg", 10, false);
        assert_eq!(backend.queries(), ["bg"]);
        assert_eq!(
            found
                .exact
                .iter()
                .map(|hit| hit.path.clone())
                .collect::<Vec<_>>(),
            [PathBuf::from(r"C:\docs\报告.docx")]
        );
        assert!(!found.exact[0].highlights.is_empty());
    }

    // ───────────────────────── Search pipeline ─────────────────────────

    #[test]
    fn search_lists_names_as_typed_and_asks_for_similar_only_when_wanted() {
        let backend = FakeBackend::new([vec![file(r"C:\tools\validrive.exe")]]);
        let found = searched(&backend, "validrive", 10, false);
        assert_eq!(found.exact.len(), 1);
        assert_eq!(found.similar, None, "nothing asked for similar names");
        assert_eq!(backend.queries(), ["validrive"]);
        assert_eq!(backend.sorts(), [SORT_NAME_ASCENDING]);

        // Nothing matches as typed: the similar pass runs, with an Everything wildcard between
        // the letters so names with them in order come back as candidates.
        let backend =
            FakeBackend::new([Vec::new(), vec![file(r"C:\tools\vacation_list_drive.txt")]]);
        let found = searched(&backend, "validrive", 10, false);
        assert!(found.exact.is_empty());
        let similar = found.similar.unwrap();
        assert_eq!(similar.len(), 1);
        assert_eq!(
            similar[0].path,
            PathBuf::from(r"C:\tools\vacation_list_drive.txt")
        );
        assert_eq!(backend.queries(), ["validrive", "*v*a*l*i*d*r*i*v*e*"]);

        // `'` asks for names as typed only: no similar pass even with no hits.
        let backend = FakeBackend::new([Vec::new()]);
        let found = searched(&backend, "'validrive", 10, true);
        assert!(found.exact.is_empty());
        assert_eq!(found.similar, None);
        assert_eq!(
            backend.queries(),
            ["validrive"],
            "the exact marker is not Everything syntax"
        );
    }

    #[test]
    fn search_adds_visited_items() {
        let backend = FakeBackend::new([vec![file(r"C:\tools\report.txt")]]);
        let fs = FakeFs::new();
        fs.insert_dir(
            r"C:\docs",
            vec![Entry::new(
                "report.txt",
                EntryKind::File,
                1_000,
                Some(at(IN_2026)),
                0,
            )],
        );
        let mut frecency = Frecency::default();
        frecency.record(Path::new(r"C:\docs\report.txt"), false, 1_800_000_000);
        let snapshot = frecency.snapshot(1_800_000_000);
        let signals = RankSignals::new(Some(Arc::new(snapshot.clone())), None, &[]);
        let found = search(
            &backend,
            live(),
            "report",
            10,
            false,
            &Rules::default(),
            Some(&snapshot),
            &signals,
            fs.as_ref(),
            clock(),
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(
            found
                .exact
                .iter()
                .map(|hit| hit.path.clone())
                .collect::<Vec<_>>(),
            [
                PathBuf::from(r"C:\docs\report.txt"),
                PathBuf::from(r"C:\tools\report.txt")
            ],
            "the visited copy ranks first"
        );
    }

    #[test]
    fn search_keeps_filters_only_results_newest_first() {
        let backend = FakeBackend::new([vec![folder(r"C:\a\new"), folder(r"C:\a\old")]]);
        let found = searched(&backend, "folder:", 10, true);
        assert_eq!(
            found
                .exact
                .iter()
                .map(|hit| hit.path.clone())
                .collect::<Vec<_>>(),
            [PathBuf::from(r"C:\a\new"), PathBuf::from(r"C:\a\old")],
            "Everything's order is kept when there is no name to rank by"
        );
        assert_eq!(found.similar, None);
        assert_eq!(backend.sorts(), [SORT_DATE_MODIFIED_DESCENDING]);
        assert_eq!(backend.queries(), ["folder:"]);
    }

    #[test]
    fn search_keeps_at_most_the_limit() {
        let one = FakeBackend::new([vec![file(r"C:\a\report.txt"), file(r"C:\b\report.txt")]]);
        assert_eq!(searched(&one, "report", 1, false).exact.len(), 1);
        let two = FakeBackend::new([vec![file(r"C:\a\report.txt"), file(r"C:\b\report.txt")]]);
        assert_eq!(searched(&two, "report", 10, false).exact.len(), 2);
    }

    #[test]
    fn search_stops_when_cancelled() {
        let backend = FakeBackend::new([vec![file(r"C:\a\report.txt")]]);
        let cancel = AtomicBool::new(true);
        assert!(search_with(&backend, "report", 10, false, &Rules::default(), &cancel).is_none());
        assert!(backend.queries().is_empty(), "nothing was asked");
    }

    #[test]
    fn search_asks_everything_nothing_for_an_empty_query() {
        let backend = FakeBackend::new([vec![file(r"C:\a\report.txt")]]);
        let found = searched(&backend, "content:report", 10, false);
        assert!(found.exact.is_empty() && found.similar.is_none());
        assert!(backend.queries().is_empty(), "content: is not searched");
    }

    #[test]
    fn search_falls_back_when_everything_cannot_answer() {
        let backend = FakeBackend::failing();
        assert!(
            search_with(
                &backend,
                "report",
                10,
                false,
                &Rules::default(),
                &AtomicBool::new(false)
            )
            .is_none()
        );
        assert_eq!(backend.queries(), ["report"], "it was asked once");
    }
}
