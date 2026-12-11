use super::*;
use crate::snapshot;
use crate::symbol_map::test_support::{entry, test_rel};

fn file(rel: &str, defs: &[&str], mentions: &[&str]) -> ParsedFile {
    ParsedFile {
        rel: test_rel(rel),
        path: rel.to_owned(),
        size: 1,
        lines: 1,
        rank: 0.,
        in_degree: 0,
        out_degree: 0,
        dep_in_degree: 0,
        symbols: defs.iter().map(|name| entry(name, "function", 0)).collect(),
        mentions: mentions.iter().map(|name| Arc::from(*name)).collect(),
        family: "rust".into(),
        includes: Vec::new(),
        deps: Vec::new(),
    }
}

/// The same fixture in another language family.
fn file_in_family(rel: &str, family: &str, defs: &[&str], mentions: &[&str]) -> ParsedFile {
    let mut file = file(rel, defs, mentions);
    file.family = family.into();
    file
}

#[test]
fn a_file_everyone_mentions_outranks_an_isolated_one() {
    let mut files = vec![
        file("shared.rs", &["shared_api"], &[]),
        file("user_a.rs", &["a"], &["shared_api"]),
        file("user_b.rs", &["b"], &["shared_api"]),
        file("isolated.rs", &["lonely"], &[]),
    ];
    rank(&mut files);

    let rank_of = |name: &str| {
        files
            .iter()
            .find(|file| file.rel.as_std_path().to_string_lossy() == name)
            .expect("file present")
            .rank
    };
    assert!(rank_of("shared.rs") > rank_of("isolated.rs"));
    assert!(rank_of("shared.rs") > rank_of("user_a.rs"));
}

#[test]
fn self_references_do_not_create_edges() {
    let mut files = vec![file("only.rs", &["thing"], &["thing"])];
    rank(&mut files);
    // A single file keeps the whole probability mass.
    assert_eq!(files[0].rank, 1.);
}

#[test]
fn ranks_sum_to_about_one() {
    let mut files = vec![
        file("a.rs", &["alpha"], &["beta"]),
        file("b.rs", &["beta"], &["alpha"]),
    ];
    rank(&mut files);
    let sum: f32 = files.iter().map(|file| file.rank).sum();
    assert!((sum - 1.).abs() < 0.01, "sum was {sum}");
}

fn source(rel: &str, size: u64) -> SourceFile {
    SourceFile {
        rel: RelPath::new(std::path::Path::new(rel), path::PathStyle::local())
            .expect("valid test path")
            .into_arc(),
        abs_path: PathBuf::from(rel),
        size,
        modified_ns: None,
    }
}

/// What a worktree snapshot records for one file.
fn file_mtime_nanos(path: &Path) -> Option<i64> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    let since_epoch = modified.duration_since(std::time::UNIX_EPOCH).ok()?;
    i64::try_from(since_epoch.as_nanos()).ok()
}

/// Re-reads size and mtime the way the worktree watcher would, so a test
/// edit looks like an edit to the cache instead of a stale entry.
fn refresh_sources(sources: &mut [SourceFile]) {
    for source in sources {
        match std::fs::metadata(&source.abs_path) {
            Ok(metadata) => {
                source.size = metadata.len();
                source.modified_ns = file_mtime_nanos(&source.abs_path);
            }
            Err(_) => source.modified_ns = None,
        }
    }
}

/// Parses a real Rust source file through the same path the builder uses,
/// so the grammar's outline query and the identifier walk are both
/// exercised against real code rather than a fixture.
/// End-to-end build over real directories of this repository: exercises
/// the filesystem reader, language lookup, parsing, graph building and
/// ranking together. Ignored by default because it walks the repository.
#[gpui::test]
async fn builds_a_ranked_map_over_real_directories(cx: &mut gpui::TestAppContext) {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crate lives in the workspace");
    let mut sources = Vec::new();
    for directory in ["path/src", "repo_wiki/src", "text/src"] {
        let directory = root.join(directory);
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("rs") {
                continue;
            }
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            let Ok(relative) = path.strip_prefix(root) else {
                continue;
            };
            let Ok(rel) = RelPath::new(relative, path::PathStyle::local()) else {
                continue;
            };
            sources.push(SourceFile {
                rel: rel.into_arc(),
                abs_path: path.clone(),
                size: metadata.len(),
                modified_ns: file_mtime_nanos(&path),
            });
        }
    }
    assert!(!sources.is_empty(), "no sources found under {root:?}");

    let executor = cx.background_executor.clone();
    let fs = Arc::new(fs::RealFs::new(None, executor.clone()));
    let registry = Arc::new(language::LanguageRegistry::new(executor));
    registry.add(languages::language(
        "rust",
        tree_sitter_rust::LANGUAGE.into(),
    ));

    let map = build(sources, fs, registry).await;
    assert!(map.stats.parsed > 0, "stats: {:?}", map.stats);
    assert!(
        map.files.iter().any(|file| !file.symbols.is_empty()),
        "no definitions extracted"
    );
    let markdown = map.to_markdown(4_000);
    assert!(markdown.contains("Repository map"));
}

/// A small Rust project on disk: its root, and the sources a worktree
/// snapshot would list for it.
fn rust_project(files: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf, Vec<SourceFile>) {
    let directory = tempfile::tempdir().expect("temp dir");
    let root = directory.path().to_path_buf();
    let mut sources = Vec::with_capacity(files.len());
    for (rel, text) in files {
        let rel = *rel;
        let path = root.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("parent directory");
        }
        std::fs::write(&path, text).expect("source file");
        sources.push(SourceFile {
            rel: RelPath::new(Path::new(rel), path::PathStyle::local())
                .expect("valid path")
                .into_arc(),
            size: text.len() as u64,
            modified_ns: file_mtime_nanos(&path),
            abs_path: path,
        });
    }
    (directory, root, sources)
}

fn rust_registry(cx: &gpui::TestAppContext) -> Arc<LanguageRegistry> {
    let registry = Arc::new(language::LanguageRegistry::new(
        cx.background_executor.clone(),
    ));
    registry.add(languages::language(
        "rust",
        tree_sitter_rust::LANGUAGE.into(),
    ));
    registry
}

fn project_files() -> Vec<(&'static str, &'static str)> {
    vec![
        (
            "src/main.rs",
            "mod store;\nuse crate::store::Store;\nfn main() {\n    let store = Store::new();\n    store.save();\n}\n",
        ),
        (
            "src/store.rs",
            "pub struct Store {\n    items: Vec<u8>,\n}\n\nimpl Store {\n    pub fn new() -> Self {\n        Store { items: Vec::new() }\n    }\n\n    pub fn save(&self) {}\n}\n",
        ),
        ("src/util.rs", "pub fn helper() -> u32 {\n    1\n}\n"),
    ]
}

/// The renderings must not be able to tell a cached build from an uncached
/// one: same markdown, same digest, same snapshot bytes, same clipboard
/// export.
fn assert_same_output(cached: &SymbolMap, uncached: &SymbolMap, root: &Path) {
    assert_eq!(cached.stats.parsed, uncached.stats.parsed);
    assert_eq!(
        cached.to_markdown(MAX_REPO_MAP_CHARS),
        uncached.to_markdown(MAX_REPO_MAP_CHARS),
        "markdown differs"
    );
    assert_eq!(
        cached.to_digest(
            DEFAULT_DIGEST_FILES,
            DEFAULT_DIGEST_SYMBOLS_PER_FILE,
            MAX_DIGEST_CHARS
        ),
        uncached.to_digest(
            DEFAULT_DIGEST_FILES,
            DEFAULT_DIGEST_SYMBOLS_PER_FILE,
            MAX_DIGEST_CHARS
        ),
        "digest differs"
    );
    assert_eq!(
        cached.to_outline(MAX_OUTLINE_CHARS),
        uncached.to_outline(MAX_OUTLINE_CHARS),
        "outline differs"
    );
    let requested = vec![
        "src/main.rs".to_owned(),
        "src/store.rs".to_owned(),
        "src/util.rs".to_owned(),
    ];
    assert_eq!(
        cached.to_working_set(&requested, MAX_WORKING_SET_CHARS),
        uncached.to_working_set(&requested, MAX_WORKING_SET_CHARS),
        "working set differs"
    );
    let cached_snapshot = snapshot::to_json(cached, root, "2026-01-02T03:04:05Z");
    let uncached_snapshot = snapshot::to_json(uncached, root, "2026-01-02T03:04:05Z");
    assert_eq!(
        serde_json::to_string(&cached_snapshot).expect("snapshot serializes"),
        serde_json::to_string(&uncached_snapshot).expect("snapshot serializes"),
        "snapshot bytes differ"
    );
    assert_eq!(
        serde_json::to_string(&cached.json_entries()).expect("export serializes"),
        serde_json::to_string(&uncached.json_entries()).expect("export serializes"),
        "clipboard export bytes differ"
    );
}

#[gpui::test]
async fn a_cached_build_matches_the_uncached_map_and_reuses_the_second_time(
    cx: &mut gpui::TestAppContext,
) {
    let (directory, root, sources) = rust_project(&project_files());
    let cache_dir = directory.path().join("repo-maps/.cache");
    let fs = Arc::new(fs::RealFs::new(None, cx.background_executor.clone()));
    let roots = std::slice::from_ref(&root);

    let uncached = build(
        sources.clone(),
        fs.clone(),
        rust_registry(cx),
    )
    .await;

    let first = build_cached(
        sources.clone(),
        fs.clone(),
        rust_registry(cx),
        roots,
        &cache_dir,
    )
    .await;
    assert_eq!(first.parsed, 3, "the first build parses everything");
    assert_eq!(first.reused, 0);
    assert!(!first.from_memory);
    assert_same_output(&first.map, &uncached, &root);

    // Same process, files untouched: the map itself is reused, so nothing is
    // even read.
    let second = build_cached(
        sources.clone(),
        fs.clone(),
        rust_registry(cx),
        roots,
        &cache_dir,
    )
    .await;
    assert!(second.from_memory, "an unchanged map comes from memory");
    assert_eq!(second.parsed, 0);
    assert_eq!(second.built_at, first.built_at);
    assert_same_output(&second.map, &uncached, &root);

    // A new process would remember nothing, so the parses come from disk.
    forget_cached_map(roots);
    let from_disk = build_cached(
        sources.clone(),
        fs.clone(),
        rust_registry(cx),
        roots,
        &cache_dir,
    )
    .await;
    assert!(!from_disk.from_memory);
    assert_eq!(from_disk.parsed, 0, "every file came from the disk cache");
    assert_eq!(from_disk.reused, 3);
    assert_same_output(&from_disk.map, &uncached, &root);
    assert!(
        cache_dir.join(format!("{}.json", symbol_cache::key(roots))).is_file(),
        "the build leaves a cache document behind"
    );
}

#[gpui::test]
async fn each_kind_of_file_change_retries_only_the_files_it_touched(
    cx: &mut gpui::TestAppContext,
) {
    let (directory, root, mut sources) = rust_project(&project_files());
    let cache_dir = directory.path().join("repo-maps/.cache");
    let fs = Arc::new(fs::RealFs::new(None, cx.background_executor.clone()));
    let registry = rust_registry(cx);
    let roots = std::slice::from_ref(&root);

    // A fresh build every time, so each step exercises the cache document
    // and not the in-memory map.
    let rebuild = |sources: Vec<SourceFile>| {
        forget_cached_map(roots);
        let fs = fs.clone();
        let registry = registry.clone();
        let cache_dir = cache_dir.clone();
        let roots = vec![root.clone()];
        async move { build_cached(sources, fs, registry, &roots, &cache_dir).await }
    };

    let first = rebuild(sources.clone()).await;
    assert_eq!(first.parsed, 3);

    // A modification time bump with the same bytes must not be trusted.
    let touched = root.join("src/util.rs");
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(60);
    std::fs::File::options()
        .write(true)
        .open(&touched)
        .expect("the file opens")
        .set_modified(later)
        .expect("the file is touched");
    refresh_sources(&mut sources);
    let after_touch = rebuild(sources.clone()).await;
    assert_eq!(after_touch.parsed, 1, "the touched file is parsed again");
    assert_eq!(after_touch.reused, 2);

    // A size change is caught even when the clock is not.
    let grown = root.join("src/store.rs");
    let text = std::fs::read_to_string(&grown).expect("the file reads");
    std::fs::write(&grown, format!("{text}\npub fn extra() {{}}\n")).expect("the file grows");
    refresh_sources(&mut sources);
    let after_grow = rebuild(sources.clone()).await;
    assert_eq!(after_grow.parsed, 1, "the resized file is parsed again");
    assert_eq!(after_grow.reused, 2);

    // A deletion drops the file from the map and from the cache.
    std::fs::remove_file(root.join("src/util.rs")).expect("the file is removed");
    sources.retain(|source| source.abs_path != root.join("src/util.rs"));
    let after_delete = rebuild(sources.clone()).await;
    assert_eq!(after_delete.parsed, 0);
    assert_eq!(after_delete.reused, 2);
    assert_eq!(after_delete.map.files.len(), 2);
    let document = std::fs::read_to_string(cache_dir.join(format!("{}.json", symbol_cache::key(roots))))
        .expect("the document is written");
    assert!(
        !document.contains("util.rs"),
        "a deleted file must not stay in the cache"
    );

    // An addition is parsed while everything else is reused.
    let added = "src/extra.rs";
    std::fs::write(root.join(added), "pub fn added() -> u8 {\n    3\n}\n").expect("the file is added");
    let size = std::fs::metadata(root.join(added)).expect("the file stats").len();
    sources.push(SourceFile {
        rel: RelPath::new(Path::new(added), path::PathStyle::local())
            .expect("valid path")
            .into_arc(),
        abs_path: root.join(added),
        size,
        modified_ns: file_mtime_nanos(&root.join(added)),
    });
    let after_add = rebuild(sources.clone()).await;
    assert_eq!(after_add.parsed, 1, "the new file is parsed");
    assert_eq!(after_add.reused, 2);
    assert_eq!(after_add.map.files.len(), 3);

    // Whatever the history, the map equals one built from scratch.
    let uncached = build(sources, fs.clone(), rust_registry(cx)).await;
    assert_same_output(&after_add.map, &uncached, &root);
}

#[gpui::test]
async fn a_truncated_cache_document_is_discarded_instead_of_trusted(
    cx: &mut gpui::TestAppContext,
) {
    let (directory, root, sources) = rust_project(&project_files());
    let cache_dir = directory.path().join("repo-maps/.cache");
    let fs = Arc::new(fs::RealFs::new(None, cx.background_executor.clone()));
    let roots = std::slice::from_ref(&root);

    let first = build_cached(
        sources.clone(),
        fs.clone(),
        rust_registry(cx),
        roots,
        &cache_dir,
    )
    .await;
    assert_eq!(first.parsed, 3);

    let document = cache_dir.join(format!("{}.json", symbol_cache::key(roots)));
    let bytes = std::fs::read(&document).expect("the document was written");
    std::fs::write(&document, &bytes[..bytes.len() / 2]).expect("the document is truncated");

    forget_cached_map(roots);
    let second = build_cached(
        sources.clone(),
        fs.clone(),
        rust_registry(cx),
        roots,
        &cache_dir,
    )
    .await;
    assert_eq!(second.parsed, 3, "a corrupt document means parsing everything");
    assert_same_output(&second.map, &first.map, &root);

    // The next build finds a document it can use again.
    forget_cached_map(roots);
    let third = build_cached(
        sources.clone(),
        fs.clone(),
        rust_registry(cx),
        roots,
        &cache_dir,
    )
    .await;
    assert_eq!(third.parsed, 0);
    assert_eq!(third.reused, 3);
}

#[gpui::test]
async fn the_in_memory_map_is_dropped_when_a_file_changes_or_on_request(
    cx: &mut gpui::TestAppContext,
) {
    let (directory, root, mut sources) = rust_project(&project_files());
    let cache_dir = directory.path().join("repo-maps/.cache");
    let fs = Arc::new(fs::RealFs::new(None, cx.background_executor.clone()));
    let roots = std::slice::from_ref(&root);

    build_cached(
        sources.clone(),
        fs.clone(),
        rust_registry(cx),
        roots,
        &cache_dir,
    )
    .await;
    let reused = build_cached(
        sources.clone(),
        fs.clone(),
        rust_registry(cx),
        roots,
        &cache_dir,
    )
    .await;
    assert!(reused.from_memory);

    // A real edit (here: a size change) is enough; no event is needed for the
    // map to notice.
    let edited = root.join("src/main.rs");
    std::fs::write(&edited, "fn main() {\n    println!(\"changed\");\n}\n").expect("the file is edited");
    refresh_sources(&mut sources);
    let after_edit = build_cached(
        sources.clone(),
        fs.clone(),
        rust_registry(cx),
        roots,
        &cache_dir,
    )
    .await;
    assert!(!after_edit.from_memory, "an edited file drops the map");
    assert_eq!(after_edit.reused, 2);
    assert_eq!(after_edit.parsed, 1);

    // A manual refresh drops the map even when nothing changed since.
    forget_cached_map(roots);
    let after_refresh = build_cached(
        sources.clone(),
        fs.clone(),
        rust_registry(cx),
        roots,
        &cache_dir,
    )
    .await;
    assert!(!after_refresh.from_memory);
    assert_eq!(after_refresh.reused, 3);
}

#[test]
fn extracts_definitions_from_real_rust_source() {
    let language = languages::language("rust", tree_sitter_rust::LANGUAGE.into());
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/repo_map_panel.rs");
    let text = std::fs::read_to_string(&path).expect("read the panel source");
    let source = SourceFile {
        rel: RelPath::new(
            std::path::Path::new("src/repo_map_panel.rs"),
            path::PathStyle::local(),
        )
        .expect("valid path")
        .into_arc(),
        abs_path: path,
        size: text.len() as u64,
        modified_ns: None,
    };

    let parsed = parse_file(&source, &text, &language).expect("file parses");
    let names: Vec<&str> = parsed.symbols.iter().map(|symbol| &*symbol.name).collect();
    assert!(
        names.contains(&"RepoMapPanel"),
        "expected the panel type among {names:?}"
    );
    assert!(
        names.iter().any(|name| name.starts_with("push_dir_rows")),
        "expected a free function among {names:?}"
    );
    // The identifier walk should have collected plenty of mentions.
    assert!(
        parsed.mentions.len() > 50,
        "mentions: {}",
        parsed.mentions.len()
    );

    // Rust functions get a signature from their parameter list even though
    // they have no C-style declarator.
    let signature = parsed
        .symbols
        .iter()
        .find(|symbol| &*symbol.name == "push_dir_rows")
        .and_then(|symbol| symbol.signature.as_deref())
        .expect("push_dir_rows has a signature");
    assert!(signature.starts_with('('), "{signature}");

    // Kinds are normalized: no node names and no bare "symbol" fallbacks.
    let kinds: Vec<&str> = parsed.symbols.iter().map(|symbol| &*symbol.kind).collect();
    assert!(kinds.contains(&"struct"), "kinds: {kinds:?}");
    assert!(kinds.contains(&"method"), "kinds: {kinds:?}");
    assert!(
        kinds
            .iter()
            .all(|kind| !kind.contains('_') && *kind != "symbol"),
        "kinds: {kinds:?}"
    );
}

#[test]
fn select_skips_oversized_files_and_keeps_order() {
    let (kept, stats) = select(
        vec![
            source("a.rs", 10),
            source("huge.rs", MAX_FILE_BYTES + 1),
            source("b.rs", 10),
        ],
        |_| true,
    );
    let names: Vec<String> = kept
        .iter()
        .map(|file| file.rel.display(path::PathStyle::Unix).into_owned())
        .collect();
    assert_eq!(names, ["a.rs", "b.rs"]);
    assert_eq!(stats.considered, 3);
    assert_eq!(stats.too_large, 1);
}

#[test]
fn select_buckets_by_the_first_two_path_components() {
    // A monorepo keeps every crate under `crates/`: bucketing by the first
    // component alone would make one giant bucket, so each crate is a
    // bucket of its own. The bucket order follows the sorted paths, not the
    // order the caller walked them in.
    let (kept, _) = select(
        vec![
            source("crates/gpui/a.rs", 10),
            source("crates/gpui/b.rs", 10),
            source("crates/repo_wiki/c.rs", 10),
            source("src/root_file.rs", 10),
            source("ROOT.rs", 10),
        ],
        |_| true,
    );
    let names: Vec<String> = kept
        .iter()
        .map(|file| file.rel.display(path::PathStyle::Unix).into_owned())
        .collect();
    assert_eq!(
        names,
        [
            "ROOT.rs",
            "crates/gpui/a.rs",
            "crates/gpui/b.rs",
            "crates/repo_wiki/c.rs",
            "src/root_file.rs"
        ]
    );
}

#[test]
fn select_shares_the_byte_budget_between_buckets() {
    // Both buckets hold more files at the per-file cap than the budget can
    // take. A first-come scan would empty the first bucket and then start
    // the second; the quota gives each bucket the same number.
    let per_bucket = 200u32;
    let mut sources = Vec::new();
    for bucket in ["crates/first", "crates/second"] {
        for index in 0..per_bucket {
            sources.push(source(&format!("{bucket}/f{index:03}.rs"), MAX_FILE_BYTES));
        }
    }
    let (kept, stats) = select(sources, |_| true);

    let count = |prefix: &str| {
        kept.iter()
            .filter(|file| file.rel.display(path::PathStyle::Unix).starts_with(prefix))
            .count()
    };
    let expected = (MAX_TOTAL_BYTES / MAX_FILE_BYTES) as usize / 2;
    assert_eq!(count("crates/first/"), count("crates/second/"));
    assert_eq!(count("crates/first/"), expected);
    assert_eq!(stats.over_budget, 2 * per_bucket as usize - kept.len());
}

#[test]
fn a_demanding_bucket_cannot_crowd_out_a_small_one() {
    // The heavy bucket wants more files at the per-file cap than the budget
    // can take while the small bucket only wants ten tiny files. The tiny
    // bucket is offered its share before the heavy bucket can spend the
    // budget, so all ten fit.
    let mut sources = Vec::new();
    for index in 0..240u32 {
        sources.push(source(&format!("huge/f{index:03}.rs"), MAX_FILE_BYTES));
    }
    for index in 0..10u32 {
        sources.push(source(&format!("tiny/f{index:02}.rs"), 1_000));
    }
    let (kept, stats) = select(sources, |_| true);

    let count = |prefix: &str| {
        kept.iter()
            .filter(|file| file.rel.display(path::PathStyle::Unix).starts_with(prefix))
            .count()
    };
    assert_eq!(count("tiny/"), 10);
    assert_eq!(stats.over_budget, 240 - count("huge/"));
}

#[test]
fn select_is_deterministic_for_any_input_order() {
    // The caller's walk order must not decide which files make the map. The
    // sizes are mixed and exceed the budget, so quotas and the tail really
    // matter here rather than every file simply fitting.
    let mut sources = Vec::new();
    for (bucket, count) in [("crates/alpha", 250u32), ("crates/beta", 250), ("docs", 60)] {
        for index in 0..count {
            let size = 1_000 + (u64::from(index) * 7_919) % MAX_FILE_BYTES;
            sources.push(source(&format!("{bucket}/file{index:03}.rs"), size));
        }
    }
    let baseline: Vec<String> = select(sources.clone(), |_| true)
        .0
        .iter()
        .map(|file| file.rel.display(path::PathStyle::Unix).into_owned())
        .collect();
    assert!(
        baseline.len() < sources.len(),
        "the fixture must hit the budget, or this proves nothing"
    );

    for seed in 1..=32u64 {
        let mut shuffled = sources.clone();
        let mut state = seed;
        for index in (1..shuffled.len()).rev() {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let swap = (state % (index as u64 + 1)) as usize;
            shuffled.swap(index, swap);
        }
        let names: Vec<String> = select(shuffled, |_| true)
            .0
            .iter()
            .map(|file| file.rel.display(path::PathStyle::Unix).into_owned())
            .collect();
        assert_eq!(names, baseline, "seed {seed} changed the selection");
    }
}

#[test]
fn select_excludes_vendored_and_hidden_directories() {
    let (kept, stats) = select(
        vec![
            source("crates/repo_wiki/src/lib.rs", 10),
            source("crates/wu/resources/agents/node_modules/pi/index.js", 10),
            source("vendor/leftpad.c", 10),
            source("third_party/tree/sitter.c", 10),
            source("web/dist/app.js", 10),
            source("target/debug/build.rs", 10),
            source("python/.venv/lib/site-packages/x.py", 10),
            source("node_modules/pkg/top.js", 10),
            source(".hidden/file.rs", 10),
        ],
        |_| true,
    );
    let names: Vec<String> = kept
        .iter()
        .map(|file| file.rel.display(path::PathStyle::Unix).into_owned())
        .collect();
    assert_eq!(names, ["crates/repo_wiki/src/lib.rs"]);
    assert_eq!(stats.vendored_skipped, 8);
    // Vendored paths are not candidates: they never reach the budget.
    assert_eq!(stats.considered, 1);
}

#[test]
fn select_counts_files_without_a_language_as_unsupported() {
    let (kept, stats) = select(
        vec![
            source("src/lib.rs", 10),
            source("assets/logo.svg", 10),
            source("README.md", 10),
        ],
        |source| source.rel.extension() == Some("rs"),
    );
    assert_eq!(kept.len(), 1);
    assert_eq!(stats.considered, 3);
    assert_eq!(stats.unsupported, 2);
}

#[test]
fn select_skips_a_file_that_does_not_fit_and_keeps_scanning() {
    // One bucket, in path order: the budget runs out before the last of the
    // 250 kB files, so they are skipped. The small file behind them still
    // fits, which a `break` on the budget would have lost.
    let fitting = (MAX_TOTAL_BYTES / 250_000) as usize;
    let mut sources: Vec<SourceFile> = (0..fitting + 32)
        .map(|index| source(&format!("bulk/f{index:03}.rs"), 250_000))
        .collect();
    sources.push(source("bulk/z_small.rs", 1_000));
    let (kept, stats) = select(sources, |_| true);

    assert_eq!(kept.len(), fitting + 1);
    assert_eq!(
        kept.last().unwrap().rel.display(path::PathStyle::Unix),
        "bulk/z_small.rs"
    );
    assert_eq!(stats.over_budget, 32);
    assert_eq!(stats.considered, fitting + 33);
}

#[test]
fn select_stops_at_the_total_byte_budget() {
    // Many files at the per-file cap reach the total budget before the
    // file count cap does.
    let sources = (0..400u32)
        .map(|index| source(&format!("f{index:03}.rs"), MAX_FILE_BYTES))
        .collect::<Vec<_>>();
    let (kept, stats) = select(sources, |_| true);

    let total: u64 = kept.iter().map(|file| file.size).sum();
    assert!(total <= MAX_TOTAL_BYTES, "total was {total}");
    assert_eq!(kept.len(), (MAX_TOTAL_BYTES / MAX_FILE_BYTES) as usize);
    assert_eq!(stats.too_large, 0);
    assert_eq!(stats.over_budget, 400 - kept.len());
    assert_eq!(stats.considered, 400);
}

fn cpp_symbols(text: &str) -> Vec<SymbolEntry> {
    let language = languages::language("cpp", tree_sitter_cpp::LANGUAGE.into());
    let grammar = language.grammar().expect("cpp grammar is built in");
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&grammar.ts_language)
        .expect("cpp is a parseable language");
    let tree = parser.parse(text, None).expect("cpp source parses");
    collect_symbols(grammar.outline_config.as_ref(), tree.root_node(), text)
}

fn kind_of<'a>(symbols: &'a [SymbolEntry], name: &str) -> &'a str {
    symbols
        .iter()
        .find(|symbol| &*symbol.name == name)
        .map_or("<missing>", |symbol| &symbol.kind)
}

fn outline_symbols(
    language_name: &str,
    grammar_language: tree_sitter::Language,
    text: &str,
) -> Vec<SymbolEntry> {
    let language = languages::language(language_name, grammar_language);
    let grammar = language.grammar().expect("built-in grammar for test");
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&grammar.ts_language)
        .expect("parseable language");
    let tree = parser.parse(text, None).expect("source parses");
    let config = grammar
        .outline_config
        .as_ref()
        .expect("outline query for test language");
    let mut cursor = tree_sitter::QueryCursor::new();
    let mut matches = cursor.matches(&config.query, tree.root_node(), text.as_bytes());
    assert!(
        matches.next().is_some(),
        "the fixture must match {language_name}'s outline query"
    );
    collect_symbols(Some(config), tree.root_node(), text)
}

#[test]
fn a_rust_function_is_still_a_symbol() {
    let symbols = outline_symbols(
        "rust",
        tree_sitter_rust::LANGUAGE.into(),
        "pub fn refresh() {}\n",
    );
    assert_eq!(symbols.len(), 1, "symbols: {symbols:?}");
    assert_eq!(&*symbols[0].name, "refresh");
    assert_eq!(&*symbols[0].kind, "function");
}

#[test]
fn a_javascript_function_is_still_a_symbol() {
    let symbols = outline_symbols(
        "javascript",
        tree_sitter_typescript::LANGUAGE_TSX.into(),
        "function refresh() {}\n",
    );
    assert!(
        symbols.iter().any(|symbol| {
            &*symbol.name == "refresh" && &*symbol.kind == "function"
        }),
        "symbols: {symbols:?}"
    );
}

#[test]
fn json_keys_are_not_symbols() {
    let symbols = outline_symbols(
        "json",
        tree_sitter_json::LANGUAGE.into(),
        r#"{"dev": true, "theme": {"light": "ok"}}"#,
    );
    assert!(symbols.is_empty(), "symbols: {symbols:?}");
}

#[test]
fn markdown_headings_are_not_symbols() {
    let symbols = outline_symbols(
        "markdown",
        tree_sitter_md::LANGUAGE.into(),
        "# 一、模型层面的三处根本错位\n\nSome text.\n\n## 三、真正可以迁移的三样东西\n",
    );
    assert!(symbols.is_empty(), "symbols: {symbols:?}");
}

#[test]
fn yaml_keys_are_not_symbols() {
    let symbols = outline_symbols(
        "yaml",
        tree_sitter_yaml::LANGUAGE.into(),
        "dev: true\nlight: false\n",
    );
    assert!(symbols.is_empty(), "symbols: {symbols:?}");
}

#[test]
fn a_cpp_sorting_function_yields_one_function_and_no_parameters() {
    let symbols = cpp_symbols(
        r#"
void insertionSort(int arr[], int n) {
int i, key, j;
for (i = 1; i < n; i++) {
    key = arr[i];
    j = i - 1;
    while (j >= 0 && arr[j] > key) {
        arr[j + 1] = arr[j];
        j = j - 1;
    }
    arr[j + 1] = key;
}
}
"#,
    );

    let functions: Vec<&SymbolEntry> = symbols
        .iter()
        .filter(|symbol| &*symbol.kind == "function")
        .collect();
    assert_eq!(functions.len(), 1, "symbols: {symbols:?}");
    assert_eq!(&*functions[0].name, "insertionSort");
    // The parameters are the loudest source of noise in C and C++.
    assert!(
        !symbols
            .iter()
            .any(|symbol| &*symbol.name == "arr" || &*symbol.name == "n"),
        "parameters leaked into {symbols:?}"
    );
    // Locals stay, but with a readable kind instead of `init_declarator`.
    assert_eq!(kind_of(&symbols, "i"), "variable");
    assert!(
        symbols
            .iter()
            .all(|symbol| !symbol.kind.contains("declarator"))
    );
}

#[test]
fn names_inside_a_parameter_list_are_not_definitions() {
    let text = "void sort(int *values, int size);";
    let language = languages::language("cpp", tree_sitter_cpp::LANGUAGE.into());
    let grammar = language.grammar().expect("cpp grammar is built in");
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&grammar.ts_language)
        .expect("cpp is a parseable language");
    let tree = parser.parse(text, None).expect("cpp source parses");
    let root = tree.root_node();
    let node_at = |needle: &str| {
        let start = text.find(needle).expect("needle is in the source");
        root.descendant_for_byte_range(start, start + needle.len())
            .expect("node covers the needle")
    };

    assert!(is_inside_parameter_list(node_at("size")));
    assert!(!is_inside_parameter_list(node_at("sort")));
}

#[test]
fn cpp_definitions_get_readable_kinds() {
    let symbols = cpp_symbols(
        r#"
#define LIMIT 10
namespace sorting {
typedef int Count;
enum Mode { Ascending, Descending };
class Sorter {
 public:
  int count;
  void sort(int *values, int size);
};
int helper(int value);
}
"#,
    );

    assert_eq!(kind_of(&symbols, "LIMIT"), "macro");
    assert_eq!(kind_of(&symbols, "sorting"), "module");
    assert_eq!(kind_of(&symbols, "Count"), "type");
    assert_eq!(kind_of(&symbols, "Mode"), "enum");
    assert_eq!(kind_of(&symbols, "Ascending"), "variant");
    assert_eq!(kind_of(&symbols, "Sorter"), "class");
    assert_eq!(kind_of(&symbols, "count"), "field");
    assert_eq!(kind_of(&symbols, "sort"), "method");
    assert_eq!(kind_of(&symbols, "helper"), "function");
    // No raw tree-sitter node name leaks into the panel.
    assert!(
        symbols.iter().all(|symbol| !symbol.kind.contains('_')),
        "symbols: {symbols:?}"
    );
}

#[test]
fn repeated_names_collapse_within_a_definition_only() {
    let symbols = cpp_symbols(
        r#"
void first() {
int i = 0;
for (int i = 0; i < 2; i++) {
    int i = 3;
}
}
void second() {
int i = 0;
}
"#,
    );

    let count = |name: &str| {
        symbols
            .iter()
            .filter(|symbol| &*symbol.name == name)
            .count()
    };
    assert_eq!(count("i"), 2, "one `i` per function body: {symbols:?}");
    assert_eq!(count("first"), 1);
    assert_eq!(count("second"), 1);
}

#[test]
fn the_symbol_cap_keeps_shallow_definitions_first() {
    let candidates: Vec<Candidate> = (0..(MAX_SYMBOLS_PER_FILE + 20))
        .map(|index| Candidate {
            name: format!("deep_{index}").into(),
            kind: "variable",
            row: index as u32,
            tree_depth: 4,
            owner: None,
            depth: 4,
            access: None,
            signature: None,
            local: true,
        })
        .chain([Candidate {
            name: "top_level".into(),
            kind: "function",
            row: (MAX_SYMBOLS_PER_FILE + 40) as u32,
            tree_depth: 1,
            owner: None,
            depth: 0,
            access: None,
            signature: None,
            local: false,
        }])
        .collect();

    let symbols = finish_symbols(candidates);
    assert_eq!(symbols.len(), MAX_SYMBOLS_PER_FILE);
    // A late top-level definition survives; only the deepest tail is cut.
    assert!(symbols.iter().any(|symbol| &*symbol.name == "top_level"));
    assert!(
        !symbols
            .iter()
            .any(|symbol| &*symbol.name == format!("deep_{}", MAX_SYMBOLS_PER_FILE + 19))
    );
    // Whatever the cap kept stays ordered by line for the panel.
    assert!(symbols.windows(2).all(|pair| pair[0].row <= pair[1].row));
}

#[test]
fn a_parenthesized_initializer_is_a_variable_not_a_function() {
    // The exact false positive from Pi's C++ exercise project: a value list
    // that C++'s most vexing parse turns into a parameter list.
    let symbols = cpp_symbols(
        r#"
void f() {
bool total = false;
vector<bool> visited(total, false);
}
"#,
    );

    assert_eq!(
        kind_of(&symbols, "visited"),
        "variable",
        "symbols: {symbols:?}"
    );
    let visited = symbols
        .iter()
        .find(|symbol| &*symbol.name == "visited")
        .expect("visited is listed");
    assert_eq!(visited.signature.as_deref(), Some(": vector<bool>"));
    assert!(visited.local, "visited lives in f's body");
}

#[test]
fn pointer_declarators_report_the_bare_name_and_their_type() {
    let symbols = cpp_symbols(
        r#"
void f() {
ListNode dummy;
ListNode *cur = &dummy;
ListNode &alias = dummy;
}
"#,
    );

    let cur = symbols
        .iter()
        .find(|symbol| &*symbol.name == "cur")
        .expect("the pointer's name is `cur`, not `*cur`: {symbols:?}");
    assert_eq!(&*cur.kind, "variable");
    assert_eq!(cur.signature.as_deref(), Some(": ListNode*"));
    let alias = symbols
        .iter()
        .find(|symbol| &*symbol.name == "alias")
        .expect("aliases keep their name");
    assert_eq!(alias.signature.as_deref(), Some(": ListNode&"));
}

#[test]
fn function_signatures_keep_pointer_returns() {
    let symbols = cpp_symbols(
        r#"
TreeNode *make_node(int value);
TreeNode **make_handle();
"#,
    );

    let make_node = symbols
        .iter()
        .find(|symbol| &*symbol.name == "make_node")
        .expect("the pointer-returning function is listed");
    assert_eq!(make_node.signature.as_deref(), Some("(int value) -> TreeNode*"));

    let make_handle = symbols
        .iter()
        .find(|symbol| &*symbol.name == "make_handle")
        .expect("the double pointer is listed");
    assert_eq!(make_handle.signature.as_deref(), Some("() -> TreeNode**"));
}

#[test]
fn array_fields_are_listed_with_their_type() {
    let symbols = cpp_symbols(
        r#"
struct Bucket {
int data[MAX];
int *pointer;
};
"#,
    );

    let data = symbols
        .iter()
        .find(|symbol| &*symbol.name == "data")
        .expect("the array field is listed");
    assert_eq!(&*data.kind, "field");
    assert_eq!(data.signature.as_deref(), Some(": int"));
}

#[test]
fn overloads_survive_collapsing_while_prototypes_and_macros_collapse() {
    let symbols = cpp_symbols(
        r#"
vector<int> BFSShortestPath(const Group& g, int s);
vector<int> BFSShortestPath(const Group& g, int s, int t);
vector<int> BFSShortestPath(const Group& g, int s) { return {}; }
TEST(Group, 构造与初始化) { }
TEST(DFS, 遍历) { }
"#,
    );

    let overloads: Vec<&str> = symbols
        .iter()
        .filter(|symbol| &*symbol.name == "BFSShortestPath")
        .filter_map(|symbol| symbol.signature.as_deref())
        .collect();
    assert_eq!(
        overloads,
        [
            "(const Group& g, int s) -> vector<int>",
            "(const Group& g, int s, int t) -> vector<int>"
        ],
        "symbols: {symbols:?}"
    );
    // Macro invocations are not overloads: they stay a single line.
    assert_eq!(
        symbols
            .iter()
            .filter(|symbol| &*symbol.name == "TEST")
            .count(),
        1,
        "symbols: {symbols:?}"
    );
}

#[test]
fn class_members_carry_owner_access_and_signature() {
    let text = r#"
class UnionFind {
public:
explicit UnionFind(int n);
int find(int x);
bool connected(int x, int y) { return find(x) == find(y); }
protected:
std::vector<int> parent_;
std::vector<int> rank_;
};
"#;
    let symbols = cpp_symbols(text);

    let find = symbols
        .iter()
        .find(|symbol| &*symbol.name == "find")
        .expect("find is listed");
    assert_eq!(&*find.kind, "method");
    assert_eq!(find.owner.as_deref(), Some("UnionFind"));
    assert_eq!(find.access.as_deref(), Some("public"));
    assert_eq!(find.signature.as_deref(), Some("(int x) -> int"));
    assert!(find.depth > 0);

    let constructor = symbols
        .iter()
        .find(|symbol| &*symbol.name == "UnionFind" && &*symbol.kind == "method")
        .unwrap_or_else(|| panic!("the constructor is listed: {symbols:?}"));
    assert_eq!(constructor.signature.as_deref(), Some("(int n)"));

    let parent = symbols
        .iter()
        .find(|symbol| &*symbol.name == "parent_")
        .expect("the field is listed");
    assert_eq!(&*parent.kind, "field");
    assert_eq!(parent.access.as_deref(), Some("protected"));
    assert_eq!(parent.signature.as_deref(), Some(": std::vector<int>"));

    // Rendered as the tree the panel and the agent both read.
    let lines = symbol_tree_lines(&symbols, false);
    let rendered = lines.join("\n");
    assert!(rendered.contains("class UnionFind"), "{rendered}");
    assert!(rendered.contains("public:"), "{rendered}");
    assert!(rendered.contains("method find(int x) -> int"), "{rendered}");
    assert!(rendered.contains("protected:"), "{rendered}");
    assert!(
        rendered.find("public:").unwrap() < rendered.find("method find").unwrap(),
        "{rendered}"
    );
    // Locals never show up by default, and this class body has none.
    assert!(
        symbols.iter().all(|symbol| !symbol.local),
        "members are not locals: {symbols:?}"
    );
}

#[test]
fn locals_stay_out_of_the_default_rendering() {
    let text = r#"
vector<int> bfs(int start) {
queue<int> pending;
int u = 0;
int v = 1;
int w = 2;
return {};
}
"#;
    let symbols = cpp_symbols(text);
    let locals: Vec<&str> = symbols
        .iter()
        .filter(|symbol| symbol.local)
        .map(|symbol| &*symbol.name)
        .collect();
    assert_eq!(locals, ["pending", "u", "v", "w"], "{symbols:?}");

    let hidden = symbol_tree_lines(&symbols, false);
    assert_eq!(hidden.len(), 1, "{hidden:?}");
    assert!(hidden[0].contains("function bfs"), "{hidden:?}");
    assert_eq!(
        symbols
            .iter()
            .find(|symbol| &*symbol.name == "bfs")
            .and_then(|symbol| symbol.signature.as_deref()),
        Some("(int start) -> vector<int>")
    );

    let shown = symbol_tree_lines(&symbols, true);
    let rendered = shown.join("\n");
    assert!(rendered.contains("variable x4 (lines"), "{rendered}");
}

#[test]
fn degrees_count_distinct_files_on_the_ranked_edges() {
    let mut files = vec![
        file("owner.rs", &["rare_api"], &[]),
        file("user_a.rs", &["a"], &["rare_api"]),
        file("user_b.rs", &["b"], &["rare_api"]),
    ];
    rank(&mut files);

    assert_eq!(files[0].in_degree, 2, "two files reference the definition");
    assert_eq!(files[0].out_degree, 0);
    assert_eq!(files[1].out_degree, 1);
    assert_eq!(files[1].in_degree, 0);
}

#[test]
fn a_name_that_too_many_files_mention_makes_no_edge() {
    let callers = |count: usize| -> Vec<ParsedFile> {
        (0..count)
            .map(|index| file(&format!("caller{index}.rs"), &[], &["refresh"]))
            .collect()
    };
    let with_owner = |count: usize| -> Vec<ParsedFile> {
        let mut files = callers(count);
        files.push(file("owner.rs", &["refresh"], &[]));
        files
    };

    // Four files put the cap at its floor of three. At the cap the name is
    // still evidence; one more caller makes every mention vocabulary.
    let mut at_the_cap = with_owner(3);
    rank(&mut at_the_cap);
    assert_eq!(at_the_cap.last().unwrap().in_degree, 3);

    let mut past_the_cap = with_owner(4);
    rank(&mut past_the_cap);
    let owner = past_the_cap.last().unwrap();
    assert_eq!(owner.in_degree, 0, "the name is no evidence");
    assert_eq!(past_the_cap[0].out_degree, 0, "the callers gain no edge");
}

#[test]
fn shared_name_limit_scales_with_the_repository() {
    assert_eq!(shared_name_file_limit(1), 3);
    assert_eq!(shared_name_file_limit(113), 3);
    assert_eq!(shared_name_file_limit(1_565), 31);
    assert_eq!(shared_name_file_limit(10_000), 50);
}

#[test]
fn a_data_file_takes_no_part_in_the_reference_graph() {
    // JSON keys and Markdown headings are not definitions. Their names are
    // spelled like the code that consumes them, which is a coincidence
    // rather than a dependency.
    let keys = file_in_family("assets/settings/default.json", "json", &["dev", "light"], &[]);
    let mut files = vec![
        keys,
        file("src/settings.rs", &["Settings"], &[]),
        file("src/theme.rs", &["Theme"], &["dev", "light"]),
    ];
    rank(&mut files);

    assert_eq!(files[0].in_degree, 0, "no code references the keys");
    assert_eq!(files[0].out_degree, 0);
    // The mentioning side is ignored too, so `dev` gives `theme.rs` no edge
    // even though the data file defines it.
    assert_eq!(files[2].out_degree, 0);
}

#[test]
fn only_callable_and_type_names_own_an_edge() {
    // A field, a variant and a local are spellings inside something, not an
    // API another file can name, so a mention of one proves nothing.
    let mut owner = file("settings.rs", &["refresh"], &[]);
    owner.symbols = vec![
        entry("menu", "field", 0),
        entry("open", "variant", 1),
        entry("refresh", "function", 2),
    ];
    let mut files = vec![owner, file("caller.rs", &["caller_api"], &["menu", "open", "refresh"])];
    rank(&mut files);

    // Only `refresh` is an owner, so the caller has exactly one edge.
    assert_eq!(files[1].out_degree, 1);
    assert_eq!(files[0].in_degree, 1);

    let mut fields_only = file("settings.rs", &[], &[]);
    fields_only.symbols = vec![entry("menu", "field", 0), entry("open", "variant", 1)];
    let mut files = vec![
        fields_only,
        file("caller.rs", &["caller_api"], &["menu", "open"]),
    ];
    rank(&mut files);
    assert_eq!(files[1].out_degree, 0, "no owner, no edge");
    assert_eq!(files[0].in_degree, 0);
}

#[test]
fn dependency_specs_resolve_only_to_paths_that_exist() {
    let mut lib = file("crates/a/src/lib.rs", &["a"], &[]);
    lib.includes = vec![
        "mod:store".to_owned(),
        "mod:util".to_owned(),
        "mod:missing".to_owned(),
        "use:crate::util::Helper".to_owned(),
        "use:serde::Deserialize".to_owned(),
        "use:util::Thing".to_owned(),
    ];
    let mut store = file("crates/a/src/store.rs", &["b"], &[]);
    store.includes = vec!["mod:io".to_owned()];
    let util = file("crates/a/src/util.rs", &["c"], &[]);
    let io = file("crates/a/src/store/io.rs", &["d"], &[]);
    let mut page = file_in_family("web/app.tsx", "javascript", &["App"], &[]);
    page.includes = vec!["import:./theme".to_owned(), "import:react".to_owned()];
    let theme = file_in_family("web/theme.ts", "javascript", &["Theme"], &[]);

    let mut files = vec![lib, store, util, io, page, theme];
    resolve_dependencies(&mut files);

    // `mod:store` uses the `foo.rs` layout, `mod:io` the `foo/` layout, and
    // `use:crate::util::Helper` names a type in `util.rs`.
    assert_eq!(files[1].dep_in_degree, 1, "store.rs is declared by lib.rs");
    assert_eq!(files[2].dep_in_degree, 1, "util.rs is used by lib.rs");
    assert_eq!(files[3].dep_in_degree, 1, "store/io.rs is declared by store.rs");
    assert_eq!(files[5].dep_in_degree, 1, "theme.ts is imported by app.tsx");
    // Missing files, external crates and bare crate names create nothing.
    assert_eq!(files[0].dep_in_degree, 0);

    // The outgoing side is kept too: the outline and working-set renderers
    // need the resolved targets, not just their incoming count.
    let targets = |index: usize| {
        files[index]
            .deps
            .iter()
            .map(|dep| dep.display(path::PathStyle::Unix).into_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        targets(0),
        vec!["crates/a/src/store.rs", "crates/a/src/util.rs"]
    );
    assert_eq!(targets(1), vec!["crates/a/src/store/io.rs"]);
    assert_eq!(targets(4), vec!["web/theme.ts"]);
    assert!(targets(2).is_empty());
}

#[test]
fn a_name_only_counts_inside_one_language_family() {
    let mut files = vec![
        file_in_family("website/en.ts", "javascript", &["Menu"], &[]),
        file_in_family("src/ui.rs", "rust", &["Label"], &["Menu"]),
        file_in_family("website/app.tsx", "javascript", &["App"], &["Menu"]),
    ];
    rank(&mut files);

    // The Rust file writes `Menu` but means nothing the TypeScript file owns.
    assert_eq!(files[0].in_degree, 1, "only the TypeScript caller counts");
    assert_eq!(files[1].out_degree, 0);
    assert_eq!(files[2].out_degree, 1);
}

#[test]
fn a_distinctive_name_carries_more_rank_than_a_shared_one() {
    let mut files = vec![
        file("rare_owner.rs", &["rare_api"], &[]),
        file("shared_owner_a.rs", &["shared_api"], &[]),
        file("shared_owner_b.rs", &["shared_api"], &[]),
        file("caller_rare.rs", &["caller_a"], &["rare_api"]),
        file("caller_shared.rs", &["caller_b"], &["shared_api"]),
    ];
    rank(&mut files);

    let rank_of = |name: &str| {
        files
            .iter()
            .find(|file| file.rel.as_std_path().to_string_lossy() == name)
            .expect("file present")
            .rank
    };
    // One mention of a name only one file owns is worth a whole unit; one
    // mention of a name two files own is worth half to each. Counting
    // mentions instead of weighting them would make these three equal. The
    // gap is capped below 2 by the damping factor: every page keeps a floor
    // of teleport mass that the half weight does not shrink.
    let shared = rank_of("shared_owner_a.rs");
    assert!(
        (shared - rank_of("shared_owner_b.rs")).abs() < 1e-6,
        "the half weights are symmetric"
    );
    assert!(rank_of("rare_owner.rs") > 1.25 * shared, "{files:?}");
}
