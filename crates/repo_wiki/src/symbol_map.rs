//! Symbol-level repository map.
//!
//! Every file is parsed once with tree-sitter using the grammar's outline
//! query (the same queries the outline panel uses, so no per-language work is
//! needed here). Definitions become the file's symbol list; identifiers become
//! edges in a cross-file reference graph, which is ranked with PageRank so the
//! files that the rest of the repository talks about float to the top.
//!
//! Not every mention is evidence of a dependency. `init`, `new`, `run` and
//! `tests` are written by hundreds of files and implemented by dozens, so an
//! edge through one of them records shared vocabulary rather than one file
//! using another's definition. Edges are therefore weighted by how distinctive
//! the name is (see [`shared_name_file_limit`] and `mention_weight`), and the
//! `in`/`out` counts shown to agents report the same filtered edges the rank is
//! built from.
//!
//! The whole thing is a bounded, cancellable background job: it never runs
//! unless the repo map panel is opened or `/repo-map` is used, and it drops
//! its task as soon as the caller goes away.

use std::sync::Arc;

use path::rel_path::RelPath;
use serde::{Deserialize, Serialize};

pub use crate::symbol_map_build::{
    build, build_cached, forget_cached_map, project_sources, symbol_map_task, BuildOutcome,
    SourceFile, modified_nanos,
};
pub use crate::symbol_map_render::{
    file_json, symbol_json, symbol_lines, symbol_tree_lines, RepoMapOptions, SymbolLine,
};

/// Upper bound on how many files one build parses. A file costs roughly ten
/// milliseconds to read, parse and walk for identifiers, so this cap is worth
/// about thirty seconds of background work; the map is built once and cached.
///
/// This is one of two gates on a build: it stops a monorepo with hundreds of
/// thousands of files from making the map enormous, while [`MAX_TOTAL_BYTES`]
/// bounds the work in bytes. Whichever runs out first wins, and the coverage
/// line says which one did. 3000 is above the number of indexable files in this
/// repository (~2,500), so the map of wuIDE itself is complete; only a larger
/// repository sees this cap.
pub const MAX_FILES: usize = 3000;
/// Files larger than this are skipped: they are almost always generated or
/// vendored data, and parsing them dominates the runtime.
///
/// 1 MiB. The previous 256 KiB cap excluded 18 of this repository's own core
/// sources — `crates/workspace/src/workspace.rs` (677 KiB),
/// `crates/project/src/lsp_store.rs` (637 KiB), `crates/editor/src/editor.rs`
/// (454 KiB), `crates/gpui/src/window.rs` (333 KiB) and the like — so the map
/// could never rank them and an agent asking "what depends on the editor" got
/// `display_map.rs` instead of `editor.rs`. A big hand-written module is exactly
/// the file a map should name; a big generated one is already caught by
/// [`VENDORED_DIRS`] or by its language never being indexed. The cap stays as a
/// guard against a genuinely enormous single file: nothing above 1 MiB is
/// parsed, and those files are counted as `too_large` in the coverage line.
pub const MAX_FILE_BYTES: u64 = 1024 * 1024;
/// Cap on the total bytes parsed in one build, so the work stays bounded even
/// when a repository has many medium-sized files. It is the byte-side gate
/// paired with [`MAX_FILES`]: a repository can pass one and hit the other, and
/// the coverage line names the one that ran out.
///
/// 24 MiB was too tight once the file limit rose: this repository's indexable
/// set is about 32 MiB, so the byte gate alone dropped 357 files, 213 of them
/// Rust. 64 MiB holds the whole set, leaving the file count as the only gate
/// for repositories up to a few thousand files.
pub(crate) const MAX_TOTAL_BYTES: u64 = 64 * 1024 * 1024;
/// Directory names whose contents are vendored or generated rather than the
/// project's own code.
///
/// They are skipped before any budget applies, because a tracked `node_modules`
/// (this repository commits one) is invisible to `.gitignore` and its bundled
/// JavaScript would otherwise fill the whole map. Both the list and the hidden
/// directory rule are mirrored by `agents/mcp/wu-repo-map/server.js`, which uses
/// them only to explain to an agent why a path is missing from the snapshot.
pub(crate) const VENDORED_DIRS: &[&str] = &[
    "node_modules",
    "vendor",
    "third_party",
    "third-party",
    "dist",
    "site-packages",
    "target",
    ".venv",
    "venv",
    "bower_components",
    ".yarn",
    ".pnpm-store",
    "out",
    "Pods",
    "__pycache__",
    ".tox",
    ".next",
    ".nuxt",
    ".svelte-kit",
    ".gradle",
];
/// A name that more files than this mention creates no reference edge at all.
///
/// The reference graph answers "which file owns the definitions the rest of the
/// repository uses". A name written by many files cannot answer that: the
/// mention says the two files share vocabulary, not that the mentee uses the
/// mentor's definition.
///
/// The statistic is the number of files that *mention* the name, not the number
/// that define it. Definers alone do not separate the two kinds of noise:
/// `init` is defined in 106 files and mentioned by hundreds, while `Option`,
/// `Box` and `File` are defined by exactly one file — the `IconName` enum
/// carries variants with those names — and mentioned by well over a thousand
/// files, most of which mean the standard library type. Counting definers
/// therefore kept `crates/icons/src/icons.rs` first in the map, and every file
/// that wrote `Option<T>` fed it. Mentioning files catch both.
///
/// Measured on this repository: 27,469 of the 32,881 distinct names are defined
/// in exactly one file, and the names past this line are the ones with no
/// ownership signal — `new` 583 definitions, `tests` 410, `render` 297, `name`
/// 264, `from` 137, `fmt` 113, `init` 106, `default` 105 — plus the shadowed
/// standard names above.
///
/// The cap scales with the repository. Twenty is a little over one percent of
/// this repository's 1,565 indexed files, and it is where a name stops pointing
/// at an owner: at or below it a mention is one of a handful that tie two files
/// together, and above it the name is part of how the whole codebase talks. A
/// fixed 20 would be 18% of a 113-file repository, where almost no name reaches
/// it and every mention becomes an edge; one fiftieth of the indexed files keeps
/// the same fraction at any size. The floor keeps small repositories from
/// treating two or three mentions as ownership, and the ceiling stops common
/// names in very large repositories from turning into edges.
pub fn shared_name_file_limit(file_count: usize) -> usize {
    (file_count / 50).clamp(3, 50)
}

/// Definition kinds that can own an inbound reference edge.
///
/// These are the names another file can call or name as an API: functions,
/// methods, types, traits, constants, macros and modules. What is left out —
/// `field`, `variant`, `variable` and the generic `symbol` fallback — is a name
/// *inside* something: a struct field, an enum variant or a local.
/// Those spellings collide with unrelated code all over a repository — the
/// `IconName` enum "defines" `Option`, `Box` and `File`; `EditorSettingsContent`
/// "defines" `Menu`, `Full` and `Open` — and an edge through one of them says the
/// two files share a word, not that one depends on the other.
///
/// Measured on this repository: `crates/icons/src/icons.rs` owns 200 names, 198
/// of them variants, and with those counted it is the map's first file (282
/// referencing files); without them it leaves the top fifteen entirely. The
/// seven `settings_content` files that own the settings vocabulary fall out the
/// same way: `editor.rs` keeps 58 referencing files instead of 218, and never
/// reaches the first page. Tests are unaffected — `tests.rs` and `util.rs` own
/// functions, so their counts and positions do not move.
pub const OWNING_KINDS: &[&str] = &[
    "function",
    "method",
    "class",
    "struct",
    "enum",
    "trait",
    "interface",
    "type",
    "constant",
    "macro",
    "module",
];
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SymbolEntry {
    pub name: Arc<str>,
    /// The normalized category of the definition, e.g. `function`.
    pub kind: Arc<str>,
    /// Zero-based row of the definition's name.
    pub row: u32,
    /// Name of the enclosing definition (a type, function, namespace or
    /// module), when the symbol is nested inside one.
    pub owner: Option<Arc<str>>,
    /// Number of enclosing definition bodies, so the panel can indent.
    pub depth: u32,
    /// C++ access specifier of a type member.
    pub access: Option<Arc<str>>,
    /// Suffix shown after the name: parameters and return type for functions,
    /// the declared type for variables (`(int x) -> int`, `: ListNode*`).
    pub signature: Option<Arc<str>>,
    /// True when the definition lives inside a function body.
    pub local: bool,
}

#[derive(Clone, Debug)]
pub struct FileSymbols {
    pub rel: Arc<RelPath>,
    pub size: u64,
    pub rank: f32,
    /// Number of text lines in the file.
    pub lines: u32,
    /// Distinct files that reference a definition this file owns.
    ///
    /// Only edges that survived [`shared_name_file_limit`] count, so this is the same
    /// graph the rank is computed from: a file whose only inbound evidence was a
    /// name like `new` reports `0` here and does not rank as if it were called.
    pub in_degree: u32,
    /// Distinct files holding a definition this one references, under the same
    /// filter as [`FileSymbols::in_degree`].
    pub out_degree: u32,
    /// Distinct files whose `include`, `use` or `import` resolves to this file.
    ///
    /// Unlike [`FileSymbols::in_degree`] this is not inferred from names: every
    /// edge here was resolved to a real file path by
    /// `resolve_dependencies`, so it is the "certain dependency" count — the
    /// file imports this one, rather than mentioning a name this one also uses.
    pub dep_in_degree: u32,
    /// Files whose `mod`, `use`, `#include` or relative `import` this file
    /// resolves to. Only edges that resolve to a real file in the map are kept;
    /// this is the outgoing side of the certain-dependency graph.
    pub deps: Vec<Arc<RelPath>>,
    pub symbols: Vec<SymbolEntry>,
}

#[derive(Clone, Debug, Default)]
pub struct BuildStats {
    /// Files handed to the builder: everything the worktree lists except paths
    /// excluded as vendored or generated.
    pub considered: usize,
    /// Files actually parsed and kept.
    pub parsed: usize,
    /// Files skipped because they were too large.
    pub too_large: usize,
    /// Files skipped because no language (or no grammar) matched.
    pub unsupported: usize,
    /// Files that were selected but could not be read from disk.
    pub unreadable: usize,
    /// Files skipped because the remaining byte budget could not hold them.
    pub over_budget: usize,
    /// Files skipped because [`MAX_FILES`] was already reached.
    pub file_limit: usize,
    /// Files excluded as vendored or generated before any budget applied.
    pub vendored_skipped: usize,
}

#[derive(Clone, Debug, Default)]
pub struct SymbolMap {
    pub files: Vec<FileSymbols>,
    pub stats: BuildStats,
}

/// Files a first-turn digest lists.
pub const DEFAULT_DIGEST_FILES: usize = 20;
/// Symbols a digest lists per file.
pub const DEFAULT_DIGEST_SYMBOLS_PER_FILE: usize = 5;
/// Character budget for a first-turn digest.
///
/// At the usual four characters per token this is about 900 tokens, the top of
/// the 600–900 token range a digest may cost before an agent has asked for
/// anything. The full map is ten times that (40k characters ≈ 10k tokens).
pub const MAX_DIGEST_CHARS: usize = 3_600;
/// Character budget for the L0 outline: a directory tree, three representative
/// symbols per file and its resolved dependency edges (about 500 tokens).
pub const MAX_OUTLINE_CHARS: usize = 2_000;
/// Character budget for the L1 working set: full symbols for the files the
/// agent is working on, their resolved dependency targets and diagnostics
/// (about 2k tokens).
pub const MAX_WORKING_SET_CHARS: usize = 8_000;
/// How many symbols represent one file in the outline.
pub const OUTLINE_SYMBOLS_PER_FILE: usize = 3;

impl SymbolMap {
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// Files that carry at least one definition, best-ranked first.
    pub fn ranked(&self) -> impl Iterator<Item = &FileSymbols> {
        self.files.iter().filter(|file| !file.symbols.is_empty())
    }

    /// How the files are ordered, as stated in every rendering so an agent can
    /// tell why the first file is the first file. The shared-name cap comes from
    /// the same calculation `rank` uses, so the note cannot claim a limit the
    /// graph did not apply.
    pub fn order_description(&self) -> String {
        let limit = shared_name_file_limit(self.files.len());
        format!(
            "Order: referencing fan-in (desc), then IDF-weighted reference PageRank (desc), \
             then path. `in N` counts distinct files that reference a definition this file owns, \
             ignoring names shared by more than {limit} files; `out M` counts the files this one \
             references under the same rule; `deps N` counts the files whose `mod`, `use`, \
             `#include` or relative `import` resolves to this one, so it is a certain \
             dependency rather than a shared name."
        )
    }
}

impl std::fmt::Display for SymbolEntry {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{} {}", self.kind, self.name)?;
        if let Some(signature) = &self.signature {
            write!(formatter, "{signature}")?;
        }
        write!(formatter, " (line {})", self.row + 1)
    }
}

/// Character budget for one `repo_map` page.
///
/// This is the single source of truth for the agent-facing map: the snapshot
/// records it as `max_chars` and the bundled MCP server reads it from there, so
/// WuIDE's rendering and the server's cannot drift apart. `limit` is an upper
/// bound on the files of one page; the budget can end the page earlier and the
/// header says so. It covers the whole page, the list of omitted paths
/// included.
pub const MAX_REPO_MAP_CHARS: usize = 48_000;

/// Definitions one file block shows before it summarizes the rest.
///
/// A file with two hundred definitions is not more useful than its first forty:
/// an agent that wants the rest calls `symbols` for that one file. Without a cap
/// a single such block can spend a third of [`MAX_REPO_MAP_CHARS`], which makes
/// `limit` unobservable.
pub const MAX_SYMBOLS_PER_FILE_IN_MARKDOWN: usize = 40;

/// Paths one page lists after its body before summarizing the rest.
///
/// The list exists so an agent knows what it did not see, but hundreds of
/// paths cost more than the map they describe, and a caller who asked for one
/// file does not want a full directory listing. Twenty names plus a count keep
/// the page honest and inside [`MAX_REPO_MAP_CHARS`]; `files_only` and `offset`
/// show the rest. Both numbers are mirrored by
/// `agents/mcp/wu-repo-map/server.js`.
pub const MAX_OMITTED_PATHS: usize = 20;

/// The same cap for a page that asked for very few files.
pub const MAX_OMITTED_PATHS_SMALL: usize = 10;

/// How many omitted paths one page may list.
pub fn omitted_path_limit(limit: usize) -> usize {
    if limit <= 5 {
        MAX_OMITTED_PATHS_SMALL
    } else {
        MAX_OMITTED_PATHS
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::sync::Arc;

    use path::rel_path::RelPath;

    use super::{FileSymbols, SymbolEntry};

    pub(crate) fn entry(name: &str, kind: &str, row: u32) -> SymbolEntry {
        SymbolEntry {
            name: name.into(),
            kind: kind.into(),
            row,
            owner: None,
            depth: 0,
            access: None,
            signature: None,
            local: false,
        }
    }

    pub(crate) fn test_rel(rel: &str) -> Arc<RelPath> {
        RelPath::new(std::path::Path::new(rel), path::PathStyle::local())
            .expect("valid test path")
            .into_arc()
    }

    pub(crate) fn file_symbols(
        rel: &str,
        rank: f32,
        symbols: Vec<SymbolEntry>,
    ) -> FileSymbols {
        FileSymbols {
            rel: test_rel(rel),
            size: 10,
            rank,
            lines: 1,
            in_degree: 0,
            out_degree: 0,
            dep_in_degree: 0,
            deps: Vec::new(),
            symbols,
        }
    }
}
