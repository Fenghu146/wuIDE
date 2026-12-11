use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
};

use chrono::{DateTime, Utc};
use fs::Fs;
use gpui::{App, AppContext as _, Entity, Task};
use language::{Language, LanguageRegistry};
use path::rel_path::RelPath;
use project::Project;
use serde::{Deserialize, Serialize};
use streaming_iterator::StreamingIterator as _;

use crate::symbol_cache::{self, CacheEntry, FileStamp};
use crate::symbol_map::*;

/// Cap on identifiers collected per file, which bounds the reference graph.
const MAX_IDENTIFIERS_PER_FILE: usize = 4_000;
/// Cap on symbols kept per file.
const MAX_SYMBOLS_PER_FILE: usize = 200;

const PAGERANK_ITERATIONS: usize = 24;
const PAGERANK_DAMPING: f32 = 0.85;

/// Whether a definition of this kind can own an inbound reference edge.
fn owns_references(kind: &str) -> bool {
    OWNING_KINDS.contains(&kind)
}

/// The group of languages whose identifiers can name one another's definitions.
///
/// A mention only counts when the mentioning file and the defining file speak the
/// same language: `Option`, `Menu` and `theme` are spelled identically in Rust,
/// TypeScript, JSON and Markdown, so a cross-language match is a coincidence of
/// spelling. On this repository that removes 1,795 of 45,823 edges (3.9%), but
/// they are the ones that matter: 91–95% of the inbound edges of
/// `website/i18n/en.ts`, `zh-CN.ts` and `website/components/WuWindow.tsx` were
/// Rust files, which is what put three website files in the first page.
///
/// Related grammars share a group because their identifiers really do refer to
/// each other: a `.c` file includes `.h` files that the `C++` grammar claims, and
/// a `.tsx` component imports `.ts` modules. A language this list does not name
/// is its own group, so adding a grammar cannot silently borrow another's names.
fn language_family(name: &str) -> &str {
    match name {
        "Rust" => "rust",
        "C" | "C++" => "c",
        "TypeScript" | "TSX" | "JavaScript" => "javascript",
        "Python" => "python",
        "Go" => "go",
        "JSON" | "JSONC" => "json",
        "Markdown" | "Markdown Inline" => "markdown",
        "YAML" => "yaml",
        "Shell Script" => "shell",
        other => other,
    }
}

/// One file to consider, gathered from a worktree snapshot on the foreground
/// thread so the background job needs no project access.
#[derive(Clone, Debug)]
pub struct SourceFile {
    pub rel: Arc<RelPath>,
    pub abs_path: PathBuf,
    pub size: u64,
    /// The worktree snapshot's modification time in nanoseconds since the Unix
    /// epoch, or `None` when the snapshot has none.
    ///
    /// The cache fingerprints files with this rather than a fresh `stat`: the
    /// snapshot is maintained by the worktree watcher, so it is exactly as
    /// fresh as the file list the panel draws from, and reading it costs no
    /// syscall. A stat of this repository's two thousand sources measured
    /// about 0.3 s on Windows, which would be most of a cache hit's budget.
    pub modified_ns: Option<i64>,
}

/// The snapshot's mtime for one file, in the units [`SourceFile`] carries.
pub fn modified_nanos(mtime: Option<fs::MTime>) -> Option<i64> {
    let (seconds, nanos) = mtime?.to_seconds_and_nanos_for_persistence()?;
    (seconds as i64)
        .checked_mul(1_000_000_000)
        .and_then(|nanos_since_epoch| nanos_since_epoch.checked_add(nanos as i64))
}

/// Applies the vendored, size, count and byte budgets to a candidate list.
///
/// Candidates are bucketed by their first two path components (`crates/gpui`
/// and `crates/editor` are different buckets), so a monorepo whose code all
/// lives under `crates/` still gets every crate represented.
///
/// The byte budget is split evenly between the buckets instead of being spent
/// in the order the caller happened to hand files over: the panel walks the
/// heaviest directory first, another caller may walk in path order, and the map
/// must not depend on that. Each round offers every bucket with work left an
/// equal share of what remains, so a bucket that finishes early or cannot fill
/// its share returns it to the others. Whatever the shares cannot place is then
/// offered to every remaining file in path order, skipping the ones that no
/// longer fit, so a small file behind a too-large one still gets in.
///
/// Every candidate ends up in exactly one category, which is what makes the
/// coverage line honest.
fn select(
    mut sources: Vec<SourceFile>,
    is_source: impl Fn(&SourceFile) -> bool,
) -> (Vec<SourceFile>, BuildStats) {
    // The caller's order is an implementation detail of its tree walk. Sorting
    // here makes the same worktree produce the same map for every caller.
    sources.sort_by(|left, right| {
        left.rel
            .cmp(&right.rel)
            .then_with(|| left.abs_path.cmp(&right.abs_path))
    });

    let mut stats = BuildStats::default();
    let mut buckets: Vec<(String, Vec<SourceFile>)> = Vec::new();
    let mut bucket_index: HashMap<String, usize> = HashMap::new();
    for source in sources {
        if is_vendored_path(&source.rel) {
            stats.vendored_skipped += 1;
            continue;
        }
        stats.considered += 1;
        if !is_source(&source) {
            stats.unsupported += 1;
            continue;
        }
        if source.size > MAX_FILE_BYTES {
            stats.too_large += 1;
            continue;
        }
        let key = bucket_key(&source.rel);
        let bucket = match bucket_index.get(&key) {
            Some(index) => *index,
            None => {
                buckets.push((key.clone(), Vec::new()));
                let index = buckets.len() - 1;
                bucket_index.insert(key, index);
                index
            }
        };
        buckets[bucket].1.push(source);
    }

    let mut chosen = Vec::with_capacity(buckets.iter().map(|(_, files)| files.len()).sum());
    let mut taken = vec![0usize; buckets.len()];
    let mut picked = vec![0usize; buckets.len()];
    let mut total_bytes = 0u64;
    loop {
        let pending: Vec<usize> = (0..buckets.len())
            .filter(|index| taken[*index] < buckets[*index].1.len())
            .collect();
        if pending.is_empty() || chosen.len() >= MAX_FILES {
            break;
        }
        let remaining = MAX_TOTAL_BYTES.saturating_sub(total_bytes);
        if remaining == 0 {
            break;
        }
        let share = remaining / pending.len() as u64;
        let mut progressed = false;
        for index in pending {
            let mut budget = share;
            let (_, bucket) = &buckets[index];
            while taken[index] < bucket.len() && chosen.len() < MAX_FILES {
                let source = &bucket[taken[index]];
                if source.size > budget {
                    break;
                }
                budget -= source.size;
                total_bytes += source.size;
                chosen.push(source.clone());
                taken[index] += 1;
                picked[index] += 1;
                progressed = true;
            }
        }
        if progressed {
            continue;
        }
        break;
    }

    // Spend what the shares could not. The budget only shrinks from here, so a
    // file that does not fit now can never be taken and is skipped for good;
    // this is what lets a small file behind a too-large one still get in.
    loop {
        let mut added = false;
        for index in 0..buckets.len() {
            let bucket = &buckets[index].1;
            while taken[index] < bucket.len() && chosen.len() < MAX_FILES {
                let source = &bucket[taken[index]];
                if source.size > MAX_TOTAL_BYTES.saturating_sub(total_bytes) {
                    taken[index] += 1;
                    continue;
                }
                total_bytes += source.size;
                chosen.push(source.clone());
                taken[index] += 1;
                picked[index] += 1;
                added = true;
            }
        }
        if !added || chosen.len() >= MAX_FILES {
            break;
        }
    }

    let file_limit_reached = chosen.len() >= MAX_FILES;
    for (index, (_, bucket)) in buckets.iter().enumerate() {
        let skipped = bucket.len() - picked[index];
        if file_limit_reached {
            stats.file_limit += skipped;
        } else {
            stats.over_budget += skipped;
        }
    }

    (chosen, stats)
}

/// The bucket a file belongs to: its first two path components, or the first
/// one when the file sits directly in a top-level directory. Files at the
/// repository root share one bucket.
fn bucket_key(rel: &RelPath) -> String {
    let mut components = rel.components();
    let Some(first) = components.next() else {
        return String::new();
    };
    let Some(second) = components.next() else {
        return String::new();
    };
    if components.next().is_some() {
        format!("{first}/{second}")
    } else {
        first.to_string()
    }
}

/// Whether any directory on the path is vendored, generated, or hidden.
///
/// The file's own name is left out, so a hidden file such as `.gitignore` is
/// still judged by its language rather than by its name.
fn is_vendored_path(rel: &RelPath) -> bool {
    let count = rel.components().count();
    rel.components()
        .take(count.saturating_sub(1))
        .any(|component| component.starts_with('.') || VENDORED_DIRS.contains(&component))
}

/// What one build produced, and how much of it was already known.
pub struct BuildOutcome {
    pub map: Arc<SymbolMap>,
    /// When this map was built, which is earlier than now when the in-memory
    /// cache answered. Callers show it so a reused map says how old it is
    /// instead of claiming to be fresh.
    pub built_at: DateTime<Utc>,
    /// Files parsed in this build.
    pub parsed: usize,
    /// Files whose cached parse was reused.
    pub reused: usize,
    /// Whether the whole map came from memory without reading any file.
    pub from_memory: bool,
}

/// Parses `sources` and ranks them, reading and parsing every file.
///
/// This is the uncached path; [`build_cached`] is what the panel and the chat
/// call. It exists so a test can prove the cache changes nothing about the map.
///
/// Must run off the foreground thread.
pub async fn build(
    sources: Vec<SourceFile>,
    fs: Arc<dyn Fs>,
    languages: Arc<LanguageRegistry>,
) -> SymbolMap {
    let (kept, stats) = select(sources, |source| {
        languages.language_for_file_path(&source.abs_path).is_some()
    });
    let stamps = stamp_index(&kept);
    let parsed = parse_sources(kept, stats, fs, languages, None, &stamps).await;
    finish(parsed.files, parsed.stats)
}

/// Parses `sources` and ranks them, reusing what an earlier build of the same
/// map already learned.
///
/// `roots` names the map: the worktree roots whose files it covers. A map over
/// several worktrees is not the map of any one of them, so the caller has to
/// say which it wants. The in-memory map is reused only when every source still
/// has the stamp it had then, and the per-file parses in `cache_dir` are reused
/// file by file, so an edit costs one parse instead of a whole rebuild.
///
/// Must run off the foreground thread.
pub async fn build_cached(
    sources: Vec<SourceFile>,
    fs: Arc<dyn Fs>,
    languages: Arc<LanguageRegistry>,
    roots: &[PathBuf],
    cache_dir: &Path,
) -> BuildOutcome {
    let (kept, stats) = select(sources, |source| {
        languages.language_for_file_path(&source.abs_path).is_some()
    });
    let stamps = stamp_index(&kept);
    let key = symbol_cache::key(roots);

    // Comparing every source's stamp against the filesystem is what makes a
    // stale map impossible to hand out: an edit, a deletion, an addition and a
    // branch switch all change some file's stat, and cost one stat each.
    if let Some((map, built_at)) = symbol_cache::reuse(&key, &stamps.stamps) {
        let reused = map.files.len();
        log::info!("repo map: {reused} files reused from memory, built at {built_at}");
        return BuildOutcome {
            map,
            built_at,
            parsed: 0,
            reused,
            from_memory: true,
        };
    }

    let cached = symbol_cache::load::<CachedParse>(cache_dir, &key);
    let cached_files = cached.as_ref().map_or(0, Vec::len);
    // Keyed by absolute path: two worktrees of one project can hold the same
    // relative path, and their parses must not be confused for one another.
    let by_path: HashMap<String, CacheEntry<CachedParse>> = cached
        .unwrap_or_default()
        .into_iter()
        .map(|entry| (entry.payload.path.clone(), entry))
        .collect();

    let parsed = parse_sources(kept, stats, fs, languages, Some(&by_path), &stamps).await;
    // Rewriting the document is only worth its bytes when a file changed: an
    // unchanged rebuild keeps the one already on disk, untouched.
    if parsed.parsed > 0 || cached_files != parsed.files.len() {
        let entries: Vec<CacheEntry<CachedParseRef<'_>>> = parsed
            .files
            .iter()
            .filter_map(|file| {
                // Only a file the snapshot can vouch for is worth storing; one
                // without a time could never be validated again.
                let (file_size, modified_ns) = stamps.by_path.get(&file.path).copied()?;
                Some(CacheEntry {
                    file_size,
                    modified_ns,
                    payload: CachedParseRef::from(file),
                })
            })
            .collect();
        let project = roots
            .iter()
            .map(|root| root.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        symbol_cache::store(cache_dir, &key, &project, &entries);
    }

    let built_at = Utc::now();
    log::info!(
        "repo map: {} files reused, {} parsed, built at {built_at}",
        parsed.reused,
        parsed.parsed
    );
    let map = Arc::new(finish(parsed.files, parsed.stats));
    symbol_cache::remember(&key, map.clone(), built_at, stamps.stamps);
    BuildOutcome {
        map,
        built_at,
        parsed: parsed.parsed,
        reused: parsed.reused,
        from_memory: false,
    }
}

/// Drops the remembered map covering `roots`, so the next build re-reads the
/// filesystem. A manual refresh asks for a fresh look at the files, not for
/// every one of them to be parsed again, so the disk cache stays.
pub fn forget_cached_map(roots: &[PathBuf]) {
    symbol_cache::forget(&symbol_cache::key(roots));
}

/// What one parse pass produced: the files the map holds, in source order.
struct ParsedSources {
    files: Vec<ParsedFile>,
    stats: BuildStats,
    /// Files parsed now.
    parsed: usize,
    /// Files whose parse came from the cache.
    reused: usize,
}

/// Every source's stat, taken once per build.
struct StampIndex {
    /// Ordered by path, so two indexes of one file set compare equal.
    stamps: Vec<FileStamp>,
    by_path: HashMap<String, (u64, i64)>,
}

fn stamp_index(sources: &[SourceFile]) -> StampIndex {
    let mut stamps: Vec<FileStamp> = sources
        .iter()
        .filter_map(|source| {
            // A file the snapshot has no time for cannot be validated from the
            // cache, so it is left out of the index: it is parsed every build
            // and never stored.
            let modified_ns = source.modified_ns?;
            Some(FileStamp {
                path: absolute_key(&source.abs_path),
                file_size: source.size,
                modified_ns,
            })
        })
        .collect();
    stamps.sort_by(|left, right| left.path.cmp(&right.path));
    let by_path = stamps
        .iter()
        .map(|stamp| (stamp.path.clone(), (stamp.file_size, stamp.modified_ns)))
        .collect();
    StampIndex { stamps, by_path }
}

/// A file's identity for the cache: its absolute path, in one spelling for
/// every platform, so a document written on Windows is still found there.
fn absolute_key(path: &Path) -> String {
    let key = path.to_string_lossy().replace('\\', "/");
    if cfg!(windows) {
        key.to_lowercase()
    } else {
        key
    }
}

/// Reads and parses `kept`, taking each file's parse from `cached` when its
/// stat still matches. Must run off the foreground thread.
async fn parse_sources(
    kept: Vec<SourceFile>,
    mut stats: BuildStats,
    fs: Arc<dyn Fs>,
    languages: Arc<LanguageRegistry>,
    cached: Option<&HashMap<String, CacheEntry<CachedParse>>>,
    stamps: &StampIndex,
) -> ParsedSources {
    let mut parsed: Vec<ParsedFile> = Vec::with_capacity(kept.len());
    let mut reused = 0usize;
    let mut fresh = 0usize;
    for source in kept {
        // Yielding between files lets the task be dropped promptly when the
        // panel closes or a newer build starts.
        futures::future::ready(()).await;
        let path = absolute_key(&source.abs_path);
        let (file_size, modified_ns) = stamps.by_path.get(&path).copied().unwrap_or_default();
        if let Some(entry) = cached.and_then(|cached| cached.get(&path))
            && entry.file_size == file_size
            && entry.modified_ns == modified_ns
        {
            parsed.push(entry.payload.to_parsed(source.rel.clone(), source.size));
            reused += 1;
            continue;
        }
        // Unreadable files are common (vendored blobs, binaries, non-UTF-8
        // sources such as coq's SharedStack) and say nothing about the
        // project, so they stay at debug level.
        let text = match fs.load(&source.abs_path).await {
            Ok(text) => text,
            Err(error) => {
                log::debug!(
                    "repo map: skipping {}: {error:#}",
                    source.rel.display(path::PathStyle::Unix)
                );
                stats.unreadable += 1;
                continue;
            }
        };
        let language = match languages
            .load_language_for_file_path(&source.abs_path)
            .await
        {
            Ok(language) => language,
            Err(error) => {
                log::debug!(
                    "repo map: skipping {}: {error:#}",
                    source.rel.display(path::PathStyle::Unix)
                );
                stats.unsupported += 1;
                continue;
            }
        };
        // Without a grammar and an outline query there is nothing to collect.
        if !has_outline_query(&language) {
            stats.unsupported += 1;
            continue;
        }
        let Some(file) = parse_file(&source, &text, &language) else {
            stats.unsupported += 1;
            continue;
        };
        parsed.push(file);
        fresh += 1;
    }

    ParsedSources {
        files: parsed,
        stats,
        parsed: fresh,
        reused,
    }
}

/// Ranks the parsed files and turns them into the map's public shape.
fn finish(mut parsed: Vec<ParsedFile>, mut stats: BuildStats) -> SymbolMap {
    stats.parsed = parsed.len();
    resolve_dependencies(&mut parsed);
    rank(&mut parsed);
    parsed.sort_by(|a, b| {
        b.in_degree
            .cmp(&a.in_degree)
            .then_with(|| b.rank.total_cmp(&a.rank))
            .then_with(|| a.rel.as_std_path().cmp(b.rel.as_std_path()))
    });

    SymbolMap {
        files: parsed
            .into_iter()
            .map(|file| FileSymbols {
                rel: file.rel,
                size: file.size,
                rank: file.rank,
                lines: file.lines,
                in_degree: file.in_degree,
                out_degree: file.out_degree,
                dep_in_degree: file.dep_in_degree,
                deps: file.deps,
                symbols: file.symbols,
            })
            .collect(),
        stats,
    }
}

#[derive(Clone, Debug)]
struct ParsedFile {
    rel: Arc<RelPath>,
    /// Absolute path, in the same spelling the cache uses as its key.
    path: String,
    size: u64,
    lines: u32,
    rank: f32,
    in_degree: u32,
    out_degree: u32,
    symbols: Vec<SymbolEntry>,
    /// Identifiers mentioned anywhere in the file, used to build the
    /// reference graph.
    mentions: HashSet<Arc<str>>,
    /// Language group whose identifiers can name this file's definitions, from
    /// [`language_family`].
    family: Arc<str>,
    /// Import specs the file declares, tagged with their kind (`mod:`, `use:`,
    /// `include:`, `import:`). Resolved to real paths by
    /// [`resolve_dependencies`].
    includes: Vec<String>,
    /// Distinct files whose import spec resolves to this one.
    dep_in_degree: u32,
    /// Files this one's import specs resolve to, in path order.
    deps: Vec<Arc<RelPath>>,
}

/// One file's parse as the cache document holds it.
///
/// The path is a string because the document is read back without the project:
/// it is what tells two worktrees' copies of `src/lib.rs` apart. The fields
/// the ranking computes (`rank`, the degrees) are not stored, because they
/// depend on every other file in the map and are recomputed on each build.
#[derive(Deserialize)]
struct CachedParse {
    path: String,
    lines: u32,
    symbols: Vec<SymbolEntry>,
    #[serde(default)]
    mentions: Vec<Arc<str>>,
    /// The group whose identifiers can name this file's definitions, from
    /// [`language_family`]. Stored rather than derived so a cache document is
    /// self-describing; changing the grouping means bumping the cache version.
    #[serde(default)]
    family: String,
    #[serde(default)]
    includes: Vec<String>,
}

impl CachedParse {
    /// The parsed file, with the identity and size the current build knows.
    ///
    /// The size comes from the source list rather than the document so a
    /// reused file reports exactly what an uncached build would report, even
    /// when the worktree snapshot is a moment behind the disk.
    fn to_parsed(&self, rel: Arc<RelPath>, size: u64) -> ParsedFile {
        ParsedFile {
            rel,
            path: self.path.clone(),
            size,
            lines: self.lines,
            rank: 0.,
            in_degree: 0,
            out_degree: 0,
            symbols: self.symbols.clone(),
            mentions: self.mentions.iter().cloned().collect(),
            family: self.family.as_str().into(),
            includes: self.includes.clone(),
            dep_in_degree: 0,
            deps: Vec::new(),
        }
    }
}

/// A [`ParsedFile`] as it is written to the cache document.
///
/// Borrowed rather than copied so a build writes what it just parsed without
/// duplicating the symbols first. Mentions are sorted, which keeps the document
/// byte-for-byte stable across builds of the same content.
#[derive(Serialize)]
struct CachedParseRef<'a> {
    path: &'a str,
    lines: u32,
    symbols: &'a [SymbolEntry],
    mentions: Vec<&'a str>,
    family: &'a str,
    includes: &'a [String],
}

impl<'a> From<&'a ParsedFile> for CachedParseRef<'a> {
    fn from(file: &'a ParsedFile) -> Self {
        let mut mentions: Vec<&str> = file.mentions.iter().map(|mention| &**mention).collect();
        mentions.sort_unstable();
        Self {
            path: &file.path,
            lines: file.lines,
            symbols: &file.symbols,
            mentions,
            family: &file.family,
            includes: &file.includes,
        }
    }
}

/// Whether the language has both a grammar and the outline query the symbol
/// list is built from.
fn has_outline_query(language: &Language) -> bool {
    language
        .grammar()
        .is_some_and(|grammar| grammar.outline_config.is_some())
}

fn parse_file(source: &SourceFile, text: &str, language: &Arc<Language>) -> Option<ParsedFile> {
    let grammar = language.grammar()?;
    let mut parser = tree_sitter::Parser::new();
    parser.set_language(&grammar.ts_language).ok()?;
    let tree = parser.parse(text, None)?;

    let symbols = collect_symbols(grammar.outline_config.as_ref(), tree.root_node(), text);
    let family: Arc<str> = language_family(language.name().as_ref()).into();
    let (mentions, includes) = collect_references(tree.root_node(), text, &family);
    Some(ParsedFile {
        rel: source.rel.clone(),
        path: absolute_key(&source.abs_path),
        size: source.size,
        lines: text.lines().count() as u32,
        rank: 0.,
        in_degree: 0,
        out_degree: 0,
        symbols,
        mentions,
        family,
        includes,
        dep_in_degree: 0,
        deps: Vec::new(),
    })
}


/// `use crate::a::{b, c as d};` becomes `crate::a::b` and `crate::a::c`.
///
/// One level of braces is enough: every use statement in this repository nests at
/// most that deep, and a path this cannot expand is simply not resolved.
fn expand_use_path(raw: &str) -> Vec<String> {
    let text = raw.trim().trim_end_matches(';').trim();
    let text = text.strip_prefix("use ").unwrap_or(text).trim();
    let Some(open) = text.find('{') else {
        return vec![strip_alias(text)];
    };
    let head = text[..open].trim().trim_end_matches("::").trim();
    let Some(close) = text.rfind('}') else {
        return vec![strip_alias(text)];
    };
    text[open + 1..close]
        .split(',')
        .map(str::trim)
        .filter(|branch| !branch.is_empty())
        .map(|branch| {
            if branch == "self" {
                head.to_owned()
            } else {
                format!("{head}::{}", strip_alias(branch))
            }
        })
        .filter(|path| !path.is_empty())
        .collect()
}

/// Drops a trailing `as Name` from a use path.
fn strip_alias(path: &str) -> String {
    let path = path.trim();
    match path.find(" as ") {
        Some(at) => path[..at].trim().to_owned(),
        None => path.to_owned(),
    }
}

/// A definition name reported by the outline query, before the per-file cap.
struct Candidate {
    name: Arc<str>,
    kind: &'static str,
    row: u32,
    /// Depth of the matched node; shallow nodes win when the cap trims a file.
    tree_depth: usize,
    owner: Option<Arc<str>>,
    depth: u32,
    access: Option<Arc<str>>,
    signature: Option<Arc<str>>,
    local: bool,
}

/// `@item` node kinds that are data or document structure rather than a
/// definition code can call.
///
/// The editor's outline queries capture JSON keys (`pair`), YAML mapping keys
/// (`block_mapping_pair`), Markdown headings (`section`) and CSS rules
/// (`rule_set`, `media_statement`, `@import`) exactly as they capture a
/// function. Those are useful navigation targets in an editor outline, so the
/// queries stay as they are; the repo map filters here on the captured kind
/// instead of on a file extension. A setting named `dev` in a JSON file is not
/// the `dev` a Rust file mentions, and a heading is not an API at all.
const DOCUMENT_ITEM_KINDS: &[&str] = &[
    "block_mapping_pair",
    "import_statement",
    "media_statement",
    "pair",
    "rule_set",
    "section",
];

/// Runs the grammar's outline query and keeps one readable entry per
/// definition name.
///
/// Outline queries match every `@name` they can reach, so a function body's
/// local declarations and nested declarators show up next to the definitions
/// the panel is meant to list. Each match is classified into a readable kind
/// and filtered before it becomes a [`SymbolEntry`].
fn collect_symbols(
    config: Option<&language::OutlineConfig>,
    root: tree_sitter::Node<'_>,
    text: &str,
) -> Vec<SymbolEntry> {
    let Some(config) = config else {
        return Vec::new();
    };
    let bytes = text.as_bytes();
    let mut cursor = tree_sitter::QueryCursor::new();
    let mut matches = cursor.matches(&config.query, root, bytes);
    let mut candidates: Vec<Candidate> = Vec::new();
    // Prototypes and definitions of the same name, or a local declared twice,
    // are one symbol: keyed by the definition body that contains them. The
    // body's range rather than its start byte is the key, because a top-level
    // class and a member of it can both start at byte zero. The signature is
    // part of the key so overloads (`find(int)` and `find(int, int)`) stay
    // distinct while a prototype and its definition still collapse.
    let mut seen: HashSet<(usize, usize, String)> = HashSet::new();
    while let Some(mat) = matches.next() {
        let capture = |index: u32| {
            mat.captures
                .iter()
                .find(|capture| capture.index == index)
                .map(|capture| capture.node)
        };
        let (Some(name_node), Some(item_node)) = (
            capture(config.name_capture_ix),
            capture(config.item_capture_ix),
        ) else {
            continue;
        };
        if DOCUMENT_ITEM_KINDS.contains(&item_node.kind()) {
            continue;
        }
        // An `impl` block is a container, not a definition: its members are
        // listed on their own and its name only repeats the implemented type.
        if item_node.kind() == "impl_item" {
            continue;
        }
        // C and C++ outline queries capture the whole declarator for pointers
        // (`*cur`), so the readable name is the innermost declarator.
        let name_node = innermost_declarator(name_node);
        let Ok(name) = name_node.utf8_text(bytes) else {
            continue;
        };
        let name = name.trim();
        // A declarator's text can span several tokens (`(*fp)(int)`), which is
        // not a name a reader can use.
        if name.is_empty() || name.chars().any(char::is_whitespace) {
            continue;
        }
        if is_inside_parameter_list(name_node) {
            continue;
        }
        let kind = classify_kind(item_node);
        let access = member_access(item_node, bytes);
        let signature = match kind {
            "function" | "method" => function_signature(item_node, bytes),
            "variable" | "field" | "constant" => variable_signature(item_node, name_node, bytes),
            _ => None,
        };
        let body = enclosing_body(item_node);
        // Only a function with named parameters can be an overload. A macro
        // invocation such as `TEST(Group, 构造与初始化)` parses as a function
        // whose parameters are bare identifiers, and dozens of those must stay
        // one line rather than flooding the map.
        let distinguishes =
            !matches!(kind, "function" | "method") || parameters_are_named(item_node);
        let mut key = String::with_capacity(name.len() + 8);
        key.push_str(name);
        if distinguishes && let Some(signature) = signature.as_deref() {
            key.push('\u{1}');
            key.push_str(signature);
        }
        if !seen.insert((body.start_byte(), body.end_byte(), key)) {
            continue;
        }
        candidates.push(Candidate {
            name: name.into(),
            kind,
            row: name_node.start_position().row as u32,
            tree_depth: node_depth(item_node),
            owner: container_owner(item_node, bytes),
            depth: symbol_depth(item_node),
            access,
            signature,
            local: is_local(item_node),
        });
    }
    finish_symbols(candidates)
}

/// Applies the per-file cap, keeping the shallowest definitions, then orders
/// the survivors by line as the rest of the map expects.
fn finish_symbols(mut candidates: Vec<Candidate>) -> Vec<SymbolEntry> {
    candidates.sort_by_key(|candidate| (candidate.tree_depth, candidate.row));
    candidates.truncate(MAX_SYMBOLS_PER_FILE);
    candidates.sort_by_key(|candidate| candidate.row);
    candidates
        .into_iter()
        .map(|candidate| SymbolEntry {
            name: candidate.name,
            kind: candidate.kind.into(),
            row: candidate.row,
            owner: candidate.owner,
            depth: candidate.depth,
            access: candidate.access,
            signature: candidate.signature,
            local: candidate.local,
        })
        .collect()
}

/// How deeply a node is nested, used to prefer top-level definitions when a
/// file has more symbols than the cap allows.
fn node_depth(mut node: tree_sitter::Node<'_>) -> usize {
    let mut depth = 0;
    while let Some(parent) = node.parent() {
        depth += 1;
        node = parent;
    }
    depth
}

/// Follows `declarator` fields down to the identifier a reader recognizes.
fn innermost_declarator(mut node: tree_sitter::Node<'_>) -> tree_sitter::Node<'_> {
    while node.kind().ends_with("declarator") {
        // Most declarators name their inner declarator with a field, but
        // `reference_declarator` (`&alias`) leaves it unnamed.
        let child = node.child_by_field_name("declarator").or_else(|| {
            let mut cursor = node.walk();
            let children: Vec<_> = node
                .named_children(&mut cursor)
                .filter(|child| {
                    child.kind().ends_with("identifier")
                        || child.kind() == "operator_name"
                        || child.kind() == "destructor_name"
                })
                .collect();
            children.into_iter().next()
        });
        let Some(child) = child else {
            break;
        };
        node = child;
    }
    node
}

/// Kinds that nest their children one level deeper in the rendered tree.
const CONTAINERS: &[&str] = &[
    "class_definition",
    "class_specifier",
    "enum_definition",
    "enum_specifier",
    "function_definition",
    "function_item",
    "impl_item",
    "interface_declaration",
    "method_definition",
    "mod_item",
    "module",
    "module_declaration",
    "namespace_definition",
    "object_type",
    "struct_definition",
    "struct_specifier",
    "trait_definition",
    "trait_item",
    "union_specifier",
];

/// Kinds whose bodies hold statements, making everything inside them local.
const FUNCTION_BODIES: &[&str] = &[
    "arrow_function",
    "closure_expression",
    "function_definition",
    "function_item",
    "generator_function_declaration",
    "method_definition",
];

/// The nesting level a symbol is rendered at.
///
/// A C++ access level is one extra step, so members sit one level below their
/// `public:`/`private:` label instead of next to it.
fn symbol_depth(mut node: tree_sitter::Node<'_>) -> u32 {
    let mut depth = 0;
    while let Some(parent) = node.parent() {
        if CONTAINERS.contains(&parent.kind()) || parent.kind() == "field_declaration_list" {
            depth += 1;
        }
        node = parent;
    }
    depth
}

fn is_local(mut node: tree_sitter::Node<'_>) -> bool {
    while let Some(parent) = node.parent() {
        if FUNCTION_BODIES.contains(&parent.kind()) {
            return true;
        }
        node = parent;
    }
    false
}

/// The name of the closest enclosing definition that has one.
fn container_owner(mut node: tree_sitter::Node<'_>, bytes: &[u8]) -> Option<Arc<str>> {
    while let Some(parent) = node.parent() {
        if CONTAINERS.contains(&parent.kind())
            && let Some(name) = container_name(parent, bytes)
        {
            return Some(name);
        }
        node = parent;
    }
    None
}

fn container_name(node: tree_sitter::Node<'_>, bytes: &[u8]) -> Option<Arc<str>> {
    let name_node = match node.kind() {
        "function_definition" | "function_item" | "method_definition" => {
            innermost_declarator(node.child_by_field_name("declarator")?)
        }
        "impl_item" => node.child_by_field_name("type")?,
        "class_definition"
        | "class_specifier"
        | "enum_definition"
        | "enum_specifier"
        | "interface_declaration"
        | "mod_item"
        | "module"
        | "module_declaration"
        | "namespace_definition"
        | "object_type"
        | "struct_definition"
        | "struct_specifier"
        | "trait_definition"
        | "trait_item"
        | "union_specifier" => node.child_by_field_name("name")?,
        _ => return None,
    };
    let text = name_node.utf8_text(bytes).ok()?.trim();
    if text.is_empty() {
        None
    } else {
        Some(text.into())
    }
}

/// The C++ access specifier governing a member, from the last `access_specifier`
/// that precedes it inside the enclosing class body.
fn member_access(mut node: tree_sitter::Node<'_>, bytes: &[u8]) -> Option<Arc<str>> {
    while let Some(parent) = node.parent() {
        if parent.kind() == "field_declaration_list" {
            let owner = parent.parent()?;
            let mut access = if owner.kind() == "class_specifier" {
                "private"
            } else {
                "public"
            };
            let mut cursor = parent.walk();
            for child in parent.named_children(&mut cursor) {
                if child.start_byte() >= node.start_byte() {
                    break;
                }
                if child.kind() == "access_specifier"
                    && let Ok(text) = child.utf8_text(bytes)
                {
                    access = text.trim().trim_end_matches(':').trim();
                }
            }
            return Some(access.into());
        }
        if matches!(
            parent.kind(),
            "class_specifier" | "struct_specifier" | "union_specifier"
        ) {
            break;
        }
        node = parent;
    }
    None
}

/// The parameter list and return type of a function, rendered after its name.
fn function_signature(item: tree_sitter::Node<'_>, bytes: &[u8]) -> Option<Arc<str>> {
    // C and C++ hang the parameters off a function declarator.
    if let Some(declarator) = find_function_declarator(item)
        && let Some(parameters) = declarator.child_by_field_name("parameters")
    {
        let parameters = normalize_whitespace(parameters.utf8_text(bytes).ok()?);
        let decorations = declarator_decorations(declarator);
        return Some(match declared_type(item, bytes) {
            Some(return_type) => format!("{parameters} -> {return_type}{decorations}").into(),
            None => parameters.into(),
        });
    }
    // Other grammars put them on the item, and name the return type.
    let parameters = item.child_by_field_name("parameters")?;
    let parameters = normalize_whitespace(parameters.utf8_text(bytes).ok()?);
    let return_type = item
        .child_by_field_name("return_type")
        .or_else(|| item.child_by_field_name("type"))
        .and_then(|node| node.utf8_text(bytes).ok())
        .map(normalize_whitespace)
        .filter(|text| !text.is_empty());
    Some(match return_type {
        Some(return_type) => format!("{parameters} -> {return_type}").into(),
        None => parameters.into(),
    })
}

/// Whether a function's parameters carry names, which is what tells a real
/// overload from a macro call shaped like a function declaration.
fn parameters_are_named(item: tree_sitter::Node<'_>) -> bool {
    let Some(declarator) = find_function_declarator(item) else {
        // Grammars that put the list on the item (Rust, Python) name their
        // parameters there.
        return item.child_by_field_name("parameters").is_some();
    };
    let Some(parameters) = declarator.child_by_field_name("parameters") else {
        return false;
    };
    let mut cursor = parameters.walk();
    parameters.named_children(&mut cursor).any(|parameter| {
        parameter.child_by_field_name("declarator").is_some()
            || parameter.kind() == "variadic_parameter_declaration"
    })
}

fn find_function_declarator(node: tree_sitter::Node<'_>) -> Option<tree_sitter::Node<'_>> {
    if node.kind() == "function_declarator" {
        return Some(node);
    }
    let declared = node.child_by_field_name("declarator").or_else(|| {
        // `Group& operator=(const Group&)` wraps the function declarator in a
        // reference declarator that leaves it unnamed.
        let mut cursor = node.walk();
        let children: Vec<_> = node
            .named_children(&mut cursor)
            .filter(|child| child.kind().ends_with("declarator"))
            .collect();
        children.into_iter().next()
    });
    declared.and_then(find_function_declarator)
}

/// The `*`/`&` a declarator adds to the type written before it. `TreeNode
/// *make()` reads `() -> TreeNode*`, just as `variable_signature` reads
/// `ListNode *cur` as `: ListNode*`.
fn declarator_decorations(node: tree_sitter::Node<'_>) -> String {
    let mut decorations = String::new();
    let mut current = node.parent();
    while let Some(parent) = current {
        match parent.kind() {
            "pointer_declarator" => decorations.push('*'),
            "reference_declarator" => decorations.push('&'),
            "array_declarator" | "init_declarator" | "parenthesized_declarator" => {}
            _ => break,
        }
        current = parent.parent();
    }
    decorations
}

/// The type a declaration writes before its declarator, walked out from the
/// declarator the outline query captured.
fn declared_type(mut node: tree_sitter::Node<'_>, bytes: &[u8]) -> Option<String> {
    for _ in 0..8 {
        if let Some(type_node) = node.child_by_field_name("type")
            && let Ok(text) = type_node.utf8_text(bytes)
        {
            let text = normalize_whitespace(text);
            if !text.is_empty() {
                return Some(text);
            }
        }
        if !matches!(
            node.kind(),
            "array_declarator"
                | "declaration"
                | "field_declaration"
                | "function_declarator"
                | "function_definition"
                | "init_declarator"
                | "pointer_declarator"
                | "reference_declarator"
        ) && !node.kind().ends_with("identifier")
        {
            return None;
        }
        node = node.parent()?;
    }
    None
}

/// The declared type of a variable, with the pointer and reference markers
/// that live on its declarator (`ListNode *cur` reads `: ListNode*`).
fn variable_signature(
    item: tree_sitter::Node<'_>,
    name_node: tree_sitter::Node<'_>,
    bytes: &[u8],
) -> Option<Arc<str>> {
    let declared = declared_type(item, bytes)?;
    let mut decorations = String::new();
    let mut current = name_node.parent();
    while let Some(parent) = current {
        match parent.kind() {
            "pointer_declarator" => decorations.push('*'),
            "reference_declarator" => decorations.push('&'),
            "array_declarator" | "init_declarator" | "parenthesized_declarator" => {}
            _ => break,
        }
        current = parent.parent();
    }
    Some(format!(": {declared}{decorations}").into())
}

/// Collapses runs of whitespace so a declaration that spans lines still reads
/// as one signature.
fn normalize_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Node kinds that open a definition body. Duplicate names are only collapsed
/// within one of these, so two functions may each declare a local `i`.
const DEFINITION_BODIES: &[&str] = &[
    "class_definition",
    "class_specifier",
    "function_definition",
    "function_item",
    "impl_item",
    "interface_declaration",
    "mod_item",
    "namespace_definition",
    "struct_item",
    "struct_specifier",
    "trait_item",
];

fn enclosing_body(mut node: tree_sitter::Node<'_>) -> tree_sitter::Node<'_> {
    while let Some(parent) = node.parent() {
        if DEFINITION_BODIES.contains(&parent.kind()) {
            return parent;
        }
        node = parent;
    }
    node
}

/// Parameter names are not definitions. Outline queries are anchored on
/// definitions, but the free-form `declaration` patterns of C and C++ can
/// still reach into a parameter list, so the names are filtered by ancestry.
fn is_inside_parameter_list(node: tree_sitter::Node<'_>) -> bool {
    const PARAMETER_KINDS: &[&str] = &[
        "argument_list",
        "formal_parameters",
        "optional_parameter_declaration",
        "parameter",
        "parameter_declaration",
        "parameter_list",
        "parameters",
        "preproc_params",
        "template_parameter_list",
        "type_parameters",
        "variadic_parameter",
        "variadic_parameter_declaration",
    ];
    let mut current = Some(node);
    while let Some(node) = current {
        if PARAMETER_KINDS.contains(&node.kind()) {
            return true;
        }
        current = node.parent();
    }
    false
}

/// The readable category of a definition.
///
/// `@item` often lands on a declarator or a plain `declaration`, whose kind
/// says nothing about what is being defined. Walking up to the nearest node
/// that carries meaning (`function_definition`, `class_specifier`,
/// `field_declaration`, ...) classifies those instead of exposing the
/// tree-sitter node name.
fn classify_kind(item: tree_sitter::Node<'_>) -> &'static str {
    let mut current = Some(item);
    while let Some(node) = current {
        if let Some(kind) = semantic_kind(node) {
            return refine_kind(node, kind);
        }
        current = node.parent();
    }
    "symbol"
}

fn semantic_kind(node: tree_sitter::Node<'_>) -> Option<&'static str> {
    let kind = match node.kind() {
        "arrow_function"
        | "constructor_declaration"
        | "destructor_declaration"
        | "function_declaration"
        | "function_definition"
        | "function_item"
        | "function_signature_item"
        | "method_declaration"
        | "method_definition" => "function",
        // C++ parses `vector<bool> visited(total, false);` as a function
        // declarator, so the declarator's context decides what it is.
        "function_declarator" => {
            if is_value_initialization(node) {
                "variable"
            } else {
                "function"
            }
        }
        // A declaration covers variables and function prototypes alike.
        "declaration" | "lexical_declaration" | "variable_declaration" => {
            if declares_function(node) {
                "function"
            } else {
                "variable"
            }
        }
        "class_declaration" | "class_definition" | "class_specifier" | "object_type" => "class",
        "struct_definition" | "struct_item" | "struct_specifier" | "union_definition"
        | "union_specifier" => "struct",
        "enum_definition" | "enum_item" | "enum_specifier" => "enum",
        "enum_variant" | "enumerator" => "variant",
        "trait_declaration" | "trait_definition" | "trait_item" => "trait",
        "interface_declaration" | "interface_definition" => "interface",
        "field_declaration" | "field_definition" => {
            if declares_function(node) {
                "function"
            } else {
                "field"
            }
        }
        "property_declaration" | "public_field_definition" => "field",
        "mod_item" | "module" | "module_declaration" | "namespace_definition" => "module",
        "const_item" | "constant_declaration" | "static_item" => "constant",
        "associated_type"
        | "concept_definition"
        | "type_alias_declaration"
        | "type_declaration"
        | "type_definition"
        | "type_item" => "type",
        "macro_definition" | "preproc_def" | "preproc_function_def" => "macro",
        _ => return None,
    };
    Some(kind)
}

/// Whether a declaration's declarator chain ends in a function, which tells a
/// prototype (`void sort(int);`) from a variable (`int i = 0;`).
fn declares_function(node: tree_sitter::Node<'_>) -> bool {
    let mut cursor = node.walk();
    let declarators: Vec<_> = node
        .children_by_field_name("declarator", &mut cursor)
        .collect();
    declarators.into_iter().any(declarator_is_function)
}

fn declarator_is_function(declarator: tree_sitter::Node<'_>) -> bool {
    if declarator.kind() == "function_declarator" {
        return !is_value_initialization(declarator);
    }
    let mut cursor = declarator.walk();
    let nested: Vec<_> = declarator
        .children_by_field_name("declarator", &mut cursor)
        .collect();
    nested.into_iter().any(declarator_is_function)
}

/// Whether a function declarator is really a variable initialized with a
/// parenthesized value list (`vector<bool> visited(total, false);`).
///
/// C++ resolves the most vexing parse by name lookup, which a syntax tree does
/// not have. Inside a function body, a declarator whose parameters are bare
/// non-builtin identifiers is a value list in practice, not a nested prototype.
fn is_value_initialization(declarator: tree_sitter::Node<'_>) -> bool {
    if declarator.kind() != "function_declarator" || !is_local(declarator) {
        return false;
    }
    let Some(parameters) = declarator.child_by_field_name("parameters") else {
        return false;
    };
    if parameters.named_child_count() == 0 {
        return false;
    }
    let mut cursor = parameters.walk();
    parameters.named_children(&mut cursor).all(|parameter| {
        parameter.kind() == "parameter_declaration"
            && parameter.child_by_field_name("declarator").is_none()
            && parameter
                .child_by_field_name("type")
                .is_some_and(|kind| kind.kind() != "primitive_type")
    })
}

/// A function that lives in a type body is a method, not a free function.
fn refine_kind(node: tree_sitter::Node<'_>, kind: &'static str) -> &'static str {
    if kind == "function" && has_type_ancestor(node) {
        "method"
    } else {
        kind
    }
}

fn has_type_ancestor(node: tree_sitter::Node<'_>) -> bool {
    const TYPE_BODIES: &[&str] = &[
        "class_definition",
        "class_specifier",
        "impl_item",
        "interface_declaration",
        "object_type",
        "struct_specifier",
        "trait_item",
    ];
    let mut current = node.parent();
    while let Some(parent) = current {
        if TYPE_BODIES.contains(&parent.kind()) {
            return true;
        }
        current = parent.parent();
    }
    false
}

/// Collects identifier-shaped tokens and the import specs a file declares, in
/// one walk of the tree.
///
/// Every tree-sitter grammar in this repository names identifiers with a
/// `*_identifier` kind, which keeps the mention side language-agnostic without a
/// per-language tags query. The specs are tagged with the rule that resolves
/// them: `mod:name`, `use:crate::a::b`, `include:path.h`, `import:./path`.
///
/// Only specs that name a file are kept. A Rust inline `mod foo { ... }` is a
/// declaration, not an include, so it is skipped — treating its text as a path is
/// what used to point every inline test module at the shallowest `tests.rs`.
/// `use serde::Deserialize` is kept as a spec and refused later by
/// [`resolve_dependencies`], which knows the crate's module tree.
fn collect_references(
    root: tree_sitter::Node<'_>,
    text: &str,
    family: &str,
) -> (HashSet<Arc<str>>, Vec<String>) {
    let bytes = text.as_bytes();
    let mut mentions: HashSet<Arc<str>> = HashSet::new();
    let mut includes = Vec::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        let kind = node.kind();
        // The mention cap bounds the reference graph; the walk itself continues
        // so an import declared late in a huge file is still seen.
        if mentions.len() < MAX_IDENTIFIERS_PER_FILE
            && kind.ends_with("identifier")
            && let Ok(name) = node.utf8_text(bytes)
            && !name.is_empty()
        {
            mentions.insert(name.into());
        }
        match (family, kind) {
            ("rust", "mod_item") => {
                if node.child_by_field_name("body").is_none()
                    && let Some(name) = node.child_by_field_name("name")
                    && let Ok(raw) = name.utf8_text(bytes)
                {
                    includes.push(format!("mod:{raw}"));
                }
            }
            ("rust", "use_declaration") => {
                if let Ok(raw) = node.utf8_text(bytes) {
                    for path in expand_use_path(raw) {
                        includes.push(format!("use:{path}"));
                    }
                }
            }
            ("c", "preproc_include") => {
                if let Some(path) = node.child_by_field_name("path")
                    && let Ok(raw) = path.utf8_text(bytes)
                    && let Some(spec) = raw.trim().strip_prefix('"')
                    && let Some(spec) = spec.strip_suffix('"')
                {
                    includes.push(format!("include:{spec}"));
                }
            }
            ("javascript", "import_statement" | "export_statement") => {
                let source = node
                    .child_by_field_name("source")
                    .or_else(|| node.child_by_field_name("path"));
                if let Some(source) = source
                    && let Ok(raw) = source.utf8_text(bytes)
                {
                    let spec = raw.trim().trim_matches(|c| c == '"' || c == '\'');
                    if spec.starts_with('.') {
                        includes.push(format!("import:{spec}"));
                    }
                }
            }
            _ => {}
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            stack.push(child);
        }
    }
    (mentions, includes)
}

/// The weight one mention of `name` gives to each file that defines it.
///
/// `1 / df`, where `df` is the number of files defining the name, so a mention
/// always hands out a total of exactly one unit of weight no matter how many
/// files share the name: a name only one file owns points at it with the whole
/// unit and a name twenty files own splits it.
///
/// The alternative shape, `1 / (1 + ln df)`, decays far more gently (0.59 at
/// `df = 2`, still 0.25 at `df = 20`), which keeps the total weight of a mention
/// growing with `df`: files that write generic vocabulary would then keep more
/// outgoing mass than files that write distinctive names, and the spread of one
/// mention over twenty definers would outweigh a single unambiguous reference.
/// `1 / df` is also exact in binary for the small `df` values that matter, so
/// two builds of the same file set rank bit for bit identically.
fn mention_weight(definers: usize) -> f32 {
    1. / definers as f32
}

/// Resolves every file's import specs to the files they actually name, and sets
/// [`FileSymbols::dep_in_degree`] on the targets.
///
/// This is the only place a spec becomes an edge, and it refuses anything it
/// cannot prove: `use crate::a::b` resolves inside the crate's own module tree,
/// `mod x;` looks where rustc looks, `#include "x.h"` and `import "./x"` follow
/// the path they spell. A bare name — `use serde::Deserialize`, `import "react"`,
/// `#include <stdio.h>` — names something outside the map, so it creates nothing.
/// Guessing by file stem is what used to send every `use serde::…` in this
/// repository to `crates/util/src/serde.rs` and every inline `mod tests` to the
/// shallowest `tests.rs`.
fn resolve_dependencies(files: &mut [ParsedFile]) {
    let paths: Vec<String> = files
        .iter()
        .map(|file| file.rel.display(path::PathStyle::Unix).into_owned())
        .collect();
    let by_path: HashMap<&str, usize> = paths
        .iter()
        .enumerate()
        .map(|(index, path)| (path.as_str(), index))
        .collect();

    let mut incoming: Vec<u32> = vec![0; files.len()];
    let mut outgoing: Vec<Vec<usize>> = vec![Vec::new(); files.len()];
    for (index, file) in files.iter().enumerate() {
        let mut targets: HashSet<usize> = HashSet::new();
        for spec in &file.includes {
            if let Some(target) = resolve_spec(spec, &paths[index], &by_path)
                && target != index
            {
                targets.insert(target);
            }
        }
        outgoing[index] = targets.iter().copied().collect();
        outgoing[index].sort_unstable();
        for target in targets {
            incoming[target] += 1;
        }
    }
    let dependencies: Vec<Vec<Arc<RelPath>>> = outgoing
        .iter()
        .map(|targets| targets.iter().map(|target| files[*target].rel.clone()).collect())
        .collect();
    for (index, file) in files.iter_mut().enumerate() {
        file.dep_in_degree = incoming[index];
        file.deps = dependencies[index].clone();
    }
}

/// Extensions a JavaScript or TypeScript relative import may omit.
const IMPORT_EXTENSIONS: &[&str] = &["", ".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs"];

/// Resolves one tagged spec (`mod:…`, `use:…`, `include:…`, `import:…`) against
/// the files the map holds.
fn resolve_spec(spec: &str, source: &str, by_path: &HashMap<&str, usize>) -> Option<usize> {
    let (kind, rest) = spec.split_once(':')?;
    match kind {
        "mod" => resolve_module(rest, source, by_path),
        "use" => resolve_use(rest, source, by_path),
        "include" => resolve_relative(rest, source, by_path, &[""]),
        "import" => resolve_relative(rest, source, by_path, IMPORT_EXTENSIONS),
        _ => None,
    }
}

/// `mod x;` resolves to the four places rustc looks for `x`: beside the module
/// file (`foo/x.rs`, `foo/x/mod.rs`) and, for the `foo.rs` style the compiler
/// still accepts, beside it (`x.rs`, `x/mod.rs`).
fn resolve_module(name: &str, source: &str, by_path: &HashMap<&str, usize>) -> Option<usize> {
    let directory = parent_of(source);
    let base = source.rsplit('/').next().unwrap_or_default();
    let child = if matches!(base, "mod.rs" | "lib.rs" | "main.rs") {
        directory.to_owned()
    } else {
        format!("{directory}/{}", base.trim_end_matches(".rs"))
    };
    for prefix in [child.as_str(), directory] {
        let prefix = if prefix.is_empty() { "" } else { prefix };
        for candidate in [
            format!("{prefix}/{name}.rs"),
            format!("{prefix}/{name}/mod.rs"),
        ] {
            let candidate = candidate.trim_start_matches('/');
            if let Some(&index) = by_path.get(candidate) {
                return Some(index);
            }
        }
    }
    None
}

/// `use crate::a::b` resolves inside this file's crate module tree.
///
/// The longest path that names a file wins, so `use crate::editor::Editor` lands
/// on `editor.rs` (the last segment is a type, not a module) while
/// `use crate::editor::display_map` lands on `display_map.rs`. Paths that start
/// with any other root — `std`, `serde`, another crate — name nothing here.
fn resolve_use(path: &str, source: &str, by_path: &HashMap<&str, usize>) -> Option<usize> {
    let root = crate_root(source)?;
    let mut segments: Vec<&str> = path.split("::").collect();
    let mut prefix: Vec<&str> = Vec::new();
    match segments.first().copied()? {
        "crate" => {
            segments.remove(0);
        }
        "self" => {
            segments.remove(0);
            prefix = module_of(source);
        }
        "super" => {
            let mut module = module_of(source);
            while segments.first() == Some(&"super") {
                segments.remove(0);
                module.pop();
            }
            prefix = module;
        }
        _ => return None,
    }
    if segments.is_empty() || segments.iter().any(|segment| *segment == "*" || segment.is_empty()) {
        return None;
    }
    let mut full: Vec<&str> = prefix;
    full.extend(segments);
    for cut in (1..=full.len()).rev() {
        let head = full[..cut].join("/");
        for candidate in [format!("{root}/{head}.rs"), format!("{root}/{head}/mod.rs")] {
            if let Some(&index) = by_path.get(candidate.as_str()) {
                return Some(index);
            }
        }
    }
    None
}

/// `#include "x.h"` and `import "./x"` resolve against the including file's
/// directory, with the extensions the language lets the author omit.
fn resolve_relative(
    spec: &str,
    source: &str,
    by_path: &HashMap<&str, usize>,
    extensions: &[&str],
) -> Option<usize> {
    let spec = spec.replace('\\', "/");
    let base = normalize_join(parent_of(source), &spec);
    if base.is_empty() {
        return None;
    }
    for extension in extensions {
        if let Some(&index) = by_path.get(format!("{base}{extension}").as_str()) {
            return Some(index);
        }
        for index_file in ["index.ts", "index.tsx", "index.js", "index.jsx"] {
            if !extension.is_empty() {
                continue;
            }
            if let Some(&index) = by_path.get(format!("{base}/{index_file}").as_str()) {
                return Some(index);
            }
        }
    }
    None
}

/// Joins `spec` onto `base`, applying `.` and `..` the way a path would.
fn normalize_join(base: &str, spec: &str) -> String {
    let mut parts: Vec<&str> = base.split('/').filter(|part| !part.is_empty()).collect();
    for segment in spec.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

fn parent_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(parent, _)| parent)
}

/// The crate root a file belongs to: the path up to and including its `src`.
fn crate_root(source: &str) -> Option<&str> {
    let parts: Vec<&str> = source.split('/').collect();
    let src = parts.iter().position(|part| *part == "src")?;
    if src + 1 >= parts.len() {
        return None;
    }
    Some(&source[..source.find("/src/")? + 4])
}

/// The module path of a file inside its crate, as `crate::…` would spell it.
fn module_of(source: &str) -> Vec<&str> {
    let Some(root) = crate_root(source) else {
        return Vec::new();
    };
    let rest = source[root.len()..].trim_start_matches('/');
    let mut parts: Vec<&str> = rest.split('/').collect();
    let base = parts.pop().unwrap_or_default();
    if !matches!(base, "mod.rs" | "lib.rs" | "main.rs") {
        parts.push(base.trim_end_matches(".rs"));
    }
    parts
}

/// Whether a file speaks a data or document language, whose outline items are
/// filtered out by [`DOCUMENT_ITEM_KINDS`].
///
/// Their names are spelled like the code that consumes them:
/// `assets/settings/default.json` "defines" `dev`, `light` and `dark`, and the
/// Rust settings code mentions all three. Those edges are coincidences of
/// spelling, not dependencies. The definitions are gone now, so the family is
/// what keeps the mention side out of the graph too; such a file is parsed but
/// defines and references nothing.
fn is_data_file(file: &ParsedFile) -> bool {
    matches!(&*file.family, "json" | "markdown" | "yaml")
}

/// PageRank over the cross-file reference graph, and the `in`/`out` counts that
/// describe the same graph.
///
/// An edge `a -> b` means file `a` mentions a name that file `b` owns. Three
/// rules decide whether the mention is evidence at all: only
/// [`OWNING_KINDS`] can own a name, both files must be in the same
/// [`language_family`] (a `Menu` in TypeScript is not a `Menu` in Rust), and a
/// name more than [`shared_name_file_limit`] files mention is vocabulary rather
/// than a dependency. Every surviving mention weighs [`mention_weight`] of the
/// number of files owning the name. Degrees are the number of distinct files on
/// each side of those edges, so what a page prints and what the ranking used
/// cannot disagree.
fn rank(files: &mut [ParsedFile]) {
    let count = files.len();
    if count == 0 {
        return;
    }
    if count == 1 {
        files[0].rank = 1.;
        return;
    }

    let mut defined_in: HashMap<Arc<str>, Vec<usize>> = HashMap::new();
    // How many files write each name, which is what tells a definition's name
    // from vocabulary; `defined_in.len()` cannot, because a name can be defined
    // once and mentioned by every file.
    let mut mentioned_by: HashMap<Arc<str>, usize> = HashMap::new();
    for (index, file) in files.iter().enumerate() {
        if is_data_file(file) {
            continue;
        }
        for mention in &file.mentions {
            *mentioned_by.entry(mention.clone()).or_default() += 1;
        }
        for symbol in &file.symbols {
            if !owns_references(&symbol.kind) {
                continue;
            }
            defined_in
                .entry(symbol.name.clone())
                .or_default()
                .push(index);
        }
    }
    // `df` counts files, not definitions: a file that defines `new` three times
    // is still one file that owns the name.
    for definers in defined_in.values_mut() {
        definers.sort_unstable();
        definers.dedup();
    }

    // Outgoing weights per file, plus each file's total weight for
    // normalization. The cap is decided once here so the graph and the text
    // that describes it use the same number.
    let shared_limit = shared_name_file_limit(count);
    let mut edges: Vec<Vec<(usize, f32)>> = vec![Vec::new(); count];
    let mut totals: Vec<f32> = vec![0.; count];
    for (index, file) in files.iter().enumerate() {
        if is_data_file(file) {
            continue;
        }
        let mut weights: HashMap<usize, f32> = HashMap::new();
        for mention in &file.mentions {
            if mentioned_by.get(mention).copied().unwrap_or(0) > shared_limit {
                continue;
            }
            let Some(definers) = defined_in.get(mention) else {
                continue;
            };
            let weight = mention_weight(definers.len());
            for &target in definers {
                if target != index && files[target].family == file.family {
                    *weights.entry(target).or_default() += weight;
                }
            }
        }
        // Sorted, because floating point addition is not associative: two
        // builds of one file set must produce the same ranks bit for bit, and
        // a cached parse restores the mentions in a different order than the
        // parse that wrote it collected them.
        let mut outgoing: Vec<(usize, f32)> = weights.into_iter().collect();
        outgoing.sort_by_key(|(target, _)| *target);
        let total: f32 = outgoing.iter().map(|(_, weight)| weight).sum();
        if total > 0. {
            edges[index] = outgoing;
            totals[index] = total;
        }
    }

    let mut ranks = vec![1. / count as f32; count];
    let teleport = (1. - PAGERANK_DAMPING) / count as f32;
    for _ in 0..PAGERANK_ITERATIONS {
        let mut next = vec![teleport; count];
        for (index, outgoing) in edges.iter().enumerate() {
            if outgoing.is_empty() {
                continue;
            }
            let share = PAGERANK_DAMPING * ranks[index] / totals[index];
            for &(target, weight) in outgoing {
                next[target] += share * weight;
            }
        }
        ranks = next;
    }

    let mut referenced_by: Vec<u32> = vec![0; count];
    for outgoing in &edges {
        for &(target, _) in outgoing {
            referenced_by[target] += 1;
        }
    }
    for (index, file) in files.iter_mut().enumerate() {
        file.rank = ranks[index];
        file.out_degree = edges[index].len() as u32;
        file.in_degree = referenced_by[index];
    }
}

/// Lists the files of the project's visible worktrees, ignoring anything the
/// worktree already filtered out (`.gitignore`, exclusions).
pub fn project_sources(project: &Entity<Project>, cx: &App) -> Vec<SourceFile> {
    let mut sources = Vec::new();
    for worktree in project.read(cx).visible_worktrees(cx) {
        let worktree = worktree.read(cx);
        let root = worktree.abs_path();
        let snapshot = worktree.snapshot();
        for entry in snapshot.entries(false, 0) {
            if entry.kind != worktree::EntryKind::File {
                continue;
            }
            sources.push(SourceFile {
                rel: entry.path.clone(),
                abs_path: root.join(entry.path.as_std_path()),
                size: entry.size,
                modified_ns: modified_nanos(entry.mtime),
            });
        }
    }
    sources
}

/// Builds a symbol map for the whole project off the foreground thread, reusing
/// the cache. The returned task is cancelled when dropped.
pub fn symbol_map_task(project: Entity<Project>, cx: &App) -> Task<Arc<SymbolMap>> {
    if !crate::builds_map(cx) {
        return Task::ready(Arc::new(SymbolMap::default()));
    }
    let sources = project_sources(&project, cx);
    let roots: Vec<PathBuf> = project
        .read(cx)
        .visible_worktrees(cx)
        .map(|worktree| worktree.read(cx).abs_path().to_path_buf())
        .collect();
    let fs = project.read(cx).fs().clone();
    let languages = project.read(cx).languages().clone();
    let cache_dir = paths::repo_map_cache_dir();
    cx.background_spawn(async move {
        build_cached(sources, fs, languages, &roots, &cache_dir)
            .await
            .map
    })
}

#[cfg(test)]
#[path = "symbol_map_build_tests.rs"]
mod tests;
