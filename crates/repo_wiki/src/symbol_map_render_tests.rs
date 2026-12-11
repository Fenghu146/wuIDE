use super::*;
use crate::symbol_map::test_support::{entry, file_symbols, test_rel};

#[test]
fn markdown_lists_ranked_files_and_respects_the_budget() {
    let map = SymbolMap {
        files: vec![
            file_symbols("src/lib.rs", 0.5, vec![entry("main", "function", 0)]),
            file_symbols("src/big.rs", 0.1, vec![entry("other", "function", 0)]),
        ],
        stats: BuildStats::default(),
    };

    let full = map.to_markdown(10_000);
    assert!(full.contains("src/lib.rs"));
    assert!(full.contains("function main"));
    assert!(full.find("src/lib.rs") < full.find("src/big.rs"));
    assert!(full.contains("Order: referencing fan-in"));

    // The byte budget is a last resort: the first file is always shown even
    // when it does not fit, and the rest are counted rather than listed.
    let tiny = map.to_markdown(10);
    assert!(tiny.contains("src/lib.rs"), "{tiny}");
    assert!(tiny.contains("Omitted files"), "{tiny}");
    assert!(tiny.contains("… +1 more omitted"), "{tiny}");
}

#[test]
fn limit_pages_files_and_lists_the_ones_left_out() {
    let map = SymbolMap {
        files: (0..5)
            .map(|index| {
                file_symbols(
                    &format!("src/file{index}.rs"),
                    (5 - index) as f32,
                    vec![entry(&format!("item{index}"), "function", 0)],
                )
            })
            .collect(),
        stats: BuildStats::default(),
    };

    let first = map.repo_map_markdown(
        &RepoMapOptions {
            limit: 2,
            ..RepoMapOptions::default()
        },
        100_000,
    );
    assert!(first.contains("src/file0.rs"));
    assert!(first.contains("src/file1.rs"));
    assert!(!first.contains("`src/file2.rs`"), "{first}");
    // Omitted files keep their paths, so the agent can page to them.
    assert!(first.contains("Omitted files (3, paths only)"), "{first}");
    assert!(first.contains("Next page: offset=2"), "{first}");
    assert!(first.contains("src/file4.rs"), "{first}");

    let second = map.repo_map_markdown(
        &RepoMapOptions {
            limit: 2,
            offset: 2,
            ..RepoMapOptions::default()
        },
        100_000,
    );
    assert!(second.contains("`src/file2.rs`"), "{second}");
    assert!(!second.contains("`src/file0.rs`"), "{second}");
}

#[test]
fn a_block_shows_at_most_forty_symbols_and_counts_the_rest() {
    let symbols = (0..MAX_SYMBOLS_PER_FILE_IN_MARKDOWN + 5)
        .map(|index| entry(&format!("item{index}"), "function", index as u32))
        .collect();
    let map = SymbolMap {
        files: vec![file_symbols("src/big.rs", 1., symbols)],
        stats: BuildStats::default(),
    };

    let text = map.to_markdown(100_000);
    assert_eq!(
        text.matches("- function item").count(),
        MAX_SYMBOLS_PER_FILE_IN_MARKDOWN,
        "{text}"
    );
    assert!(text.contains("… +5 more symbols"), "{text}");
    assert!(
        !text.contains("item44 (line 45)"),
        "the tail belongs to `symbols`, not the page: {text}"
    );

    // `files_only` lists no symbols, so it needs no note either.
    let files_only = map.repo_map_markdown(
        &RepoMapOptions {
            files_only: true,
            ..RepoMapOptions::default()
        },
        100_000,
    );
    assert!(!files_only.contains("more symbols"), "{files_only}");
}

#[test]
fn a_page_ended_by_the_budget_says_so_in_the_header() {
    let map = SymbolMap {
        files: (0..3)
            .map(|index| {
                file_symbols(
                    &format!("src/file{index}.rs"),
                    (3 - index) as f32,
                    vec![entry(&format!("item{index}"), "function", 0)],
                )
            })
            .collect(),
        stats: BuildStats::default(),
    };

    // Room for one block and nothing more.
    let squeezed = map.repo_map_markdown(&RepoMapOptions::default(), 70);
    assert!(
        squeezed.contains("showing 1–1 of 3 files with definitions"),
        "{squeezed}"
    );
    assert!(squeezed.contains("output budget reached"), "{squeezed}");
    assert!(
        squeezed.contains("offset=1 for the next page"),
        "{squeezed}"
    );
    assert!(
        !squeezed.contains("Next page: offset=1"),
        "the header already carries the paging hint: {squeezed}"
    );

    // A page cut by `limit` is the page that was asked for.
    let paged = map.repo_map_markdown(
        &RepoMapOptions {
            limit: 1,
            ..RepoMapOptions::default()
        },
        100_000,
    );
    assert!(
        paged.contains("showing 1–1 of 3 files with definitions"),
        "{paged}"
    );
    assert!(!paged.contains("output budget reached"), "{paged}");
    assert!(paged.contains("Next page: offset=1, limit=1."), "{paged}");
}

#[test]
fn an_offset_past_the_end_says_so_instead_of_reversing_the_range() {
    let map = SymbolMap {
        files: (0..3)
            .map(|index| {
                file_symbols(
                    &format!("src/file{index}.rs"),
                    (3 - index) as f32,
                    vec![entry(&format!("item{index}"), "function", 0)],
                )
            })
            .collect(),
        stats: BuildStats::default(),
    };

    let at_the_end = map.repo_map_markdown(
        &RepoMapOptions {
            offset: 3,
            ..RepoMapOptions::default()
        },
        100_000,
    );
    assert!(
        at_the_end.contains("showing 0 of 3 files (offset 3 is past the end; use an offset below 3)"),
        "{at_the_end}"
    );
    assert!(!at_the_end.contains("showing 4–3"), "{at_the_end}");
    assert!(!at_the_end.contains("Omitted files"), "{at_the_end}");

    let beyond = map.repo_map_markdown(
        &RepoMapOptions {
            offset: 99,
            ..RepoMapOptions::default()
        },
        100_000,
    );
    assert!(
        beyond.contains("offset 99 is past the end; use an offset below 3"),
        "{beyond}"
    );
}

#[test]
fn every_page_fits_the_character_budget() {
    // 240 files with a dozen definitions each: the body and the omitted
    // list together used to cost more than the budget.
    let map = SymbolMap {
        files: (0..240)
            .map(|index| {
                file_symbols(
                    &format!("src/module{}/file{index}.rs", index % 12),
                    (240 - index) as f32,
                    (0..12)
                        .map(|symbol| entry(&format!("item{symbol}"), "function", symbol))
                        .collect(),
                )
            })
            .collect(),
        stats: BuildStats::default(),
    };

    for limit in [10usize, 20, 40] {
        let text = map.repo_map_markdown(
            &RepoMapOptions {
                limit,
                ..RepoMapOptions::default()
            },
            MAX_REPO_MAP_CHARS,
        );
        assert!(
            text.chars().count() <= MAX_REPO_MAP_CHARS,
            "limit {limit} wrote {} characters",
            text.chars().count()
        );
    }

    // `files_only` pages the same way and obeys the same budget.
    let files_only = map.repo_map_markdown(
        &RepoMapOptions {
            limit: 240,
            files_only: true,
            ..RepoMapOptions::default()
        },
        MAX_REPO_MAP_CHARS,
    );
    assert!(
        files_only.chars().count() <= MAX_REPO_MAP_CHARS,
        "files_only wrote {} characters",
        files_only.chars().count()
    );
}

#[test]
fn the_omitted_list_stops_at_twenty_paths_and_counts_the_rest() {
    let map = SymbolMap {
        files: (0..250)
            .map(|index| {
                file_symbols(
                    &format!("src/file{index}.rs"),
                    (250 - index) as f32,
                    vec![entry("item", "function", 0)],
                )
            })
            .collect(),
        stats: BuildStats::default(),
    };

    let text = map.repo_map_markdown(
        &RepoMapOptions {
            limit: 40,
            ..RepoMapOptions::default()
        },
        1_000_000,
    );
    assert!(text.contains("Omitted files (210, paths only)"), "{text}");
    let listed = text
        .lines()
        .filter(|line| line.starts_with("src/file"))
        .count();
    // The page's own file is written in backticks, so only list paths match.
    assert_eq!(listed, MAX_OMITTED_PATHS, "{text}");
    assert!(text.contains("`src/file0.rs`"), "{text}");
    assert!(
        text.contains(&format!(
            "… +{} more omitted (call files_only or raise offset to list them)",
            210 - MAX_OMITTED_PATHS
        )),
        "{text}"
    );
}

#[test]
fn a_one_file_page_lists_half_as_many_omitted_paths() {
    let map = SymbolMap {
        files: (0..250)
            .map(|index| {
                file_symbols(
                    &format!("src/file{index}.rs"),
                    (250 - index) as f32,
                    vec![entry("item", "function", 0)],
                )
            })
            .collect(),
        stats: BuildStats::default(),
    };

    let text = map.repo_map_markdown(
        &RepoMapOptions {
            limit: 1,
            ..RepoMapOptions::default()
        },
        1_000_000,
    );
    let listed = text
        .lines()
        .filter(|line| line.starts_with("src/file"))
        .count();
    assert_eq!(listed, MAX_OMITTED_PATHS_SMALL, "{text}");
    assert!(
        text.contains(&format!(
            "… +{} more omitted (call files_only or raise offset to list them)",
            249 - MAX_OMITTED_PATHS_SMALL
        )),
        "{text}"
    );
    // `limit` picks the cap; a larger page gets the larger cap.
    assert_eq!(omitted_path_limit(5), MAX_OMITTED_PATHS_SMALL);
    assert_eq!(omitted_path_limit(6), MAX_OMITTED_PATHS);
}

#[test]
fn the_header_states_coverage_and_excluded_paths() {
    let map = SymbolMap {
        files: vec![file_symbols(
            "src/lib.rs",
            1.,
            vec![entry("main", "function", 0)],
        )],
        stats: BuildStats {
            considered: 3_368,
            parsed: 812,
            too_large: 60,
            unsupported: 1_310,
            unreadable: 2,
            over_budget: 98,
            file_limit: 1_086,
            vendored_skipped: 16_189,
        },
    };

    let text = map.to_markdown(100_000);
    assert!(
        text.contains(
            "Parsed 812 / 3368 candidate files (1310 unsupported language, 60 over 1024 KiB, \
             98 over the byte budget, 1086 beyond the 3000-file limit, 2 unreadable); \
             1 with definitions."
        ),
        "{text}"
    );
    assert!(
        text.contains("Excluded before scanning: 16189 vendored or generated paths."),
        "{text}"
    );
}

#[test]
fn an_empty_page_prints_no_coverage_lines() {
    let map = SymbolMap {
        files: vec![file_symbols(
            "src/lib.rs",
            1.,
            vec![entry("main", "function", 0)],
        )],
        stats: BuildStats::default(),
    };
    let text = map.to_markdown(100_000);
    assert!(!text.contains("candidate files"), "{text}");
    assert!(!text.contains("Excluded before scanning"), "{text}");
}

#[test]
fn files_only_lists_paths_and_line_counts_without_symbols() {
    let map = SymbolMap {
        files: vec![file_symbols(
            "src/lib.rs",
            1.,
            vec![entry("main", "function", 0)],
        )],
        stats: BuildStats::default(),
    };
    let text = map.repo_map_markdown(
        &RepoMapOptions {
            files_only: true,
            ..RepoMapOptions::default()
        },
        100_000,
    );
    assert!(
        text.contains("`src/lib.rs` (in 0 / out 0 / deps 0, 1 lines)"),
        "{text}"
    );
    assert!(!text.contains("function main"), "{text}");
}

#[test]
fn local_variables_are_hidden_unless_requested() {
    let symbols = vec![
        entry("find", "method", 0),
        SymbolEntry {
            local: true,
            owner: Some("find".into()),
            depth: 2,
            ..entry("i", "variable", 3)
        },
    ];
    let hidden = symbol_tree_lines(&symbols, false);
    assert_eq!(hidden.len(), 1, "{hidden:?}");
    let shown = symbol_tree_lines(&symbols, true);
    assert_eq!(shown.len(), 2, "{shown:?}");
    assert!(shown[1].contains("variable i"), "{shown:?}");
}

#[test]
fn consecutive_variables_fold_but_different_scopes_do_not() {
    let variable = |name: &str, row: u32, owner: &str| SymbolEntry {
        local: true,
        owner: Some(owner.into()),
        depth: 2,
        ..entry(name, "variable", row)
    };
    let symbols = vec![
        variable("a", 0, "first"),
        variable("b", 1, "first"),
        variable("c", 2, "first"),
        variable("d", 3, "second"),
    ];
    let lines = symbol_tree_lines(&symbols, true);
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(lines[0].contains("variable x3 (lines 1–3)"), "{lines:?}");
    assert!(lines[1].contains("variable d"), "{lines:?}");
}

#[test]
fn json_export_uses_one_based_lines_and_relative_paths() {
    let map = SymbolMap {
        files: vec![file_symbols(
            "src/lib.rs",
            1.,
            vec![entry("foo", "function", 11)],
        )],
        stats: BuildStats::default(),
    };

    let json = serde_json::to_string(&map.json_entries()).expect("values serialize");
    let actual: serde_json::Value = serde_json::from_str(&json).expect("json parses");
    let file = &actual[0];
    assert_eq!(file["path"], "src/lib.rs");
    assert_eq!(file["lines"], 1);
    assert_eq!(file["in"], 0);
    assert_eq!(file["out"], 0);
    // The clipboard export and the snapshot share these field names.
    assert_eq!(file["symbols"][0]["name"], "foo");
    assert_eq!(file["symbols"][0]["line"], 12);
    assert_eq!(file["symbols"][0]["kind"], "function");
    assert_eq!(file["symbols"][0]["local"], false);
    assert_eq!(file["symbols"][0]["depth"], 0);
}

#[test]
fn digest_shows_top_level_symbols_before_members_and_hides_locals() {
    let mut cache = entry("cache", "variable", 30);
    cache.local = true;
    let map = SymbolMap {
        files: vec![file_symbols(
            "src/game.cpp",
            0.9,
            vec![
                entry("Game", "class", 1),
                entry("board", "field", 4),
                entry("start", "method", 9),
                cache,
                entry("main", "function", 40),
            ],
        )],
        stats: BuildStats::default(),
    };

    let digest = map.to_digest(20, 4, MAX_DIGEST_CHARS);
    let line = digest.lines().nth(1).expect("one file line");
    assert_eq!(
        line,
        "`src/game.cpp` — class Game (2)、function main (41)、field board (5)、method start (10)"
    );
    assert!(!digest.contains("cache"), "{digest}");
}

#[test]
fn digest_lists_only_the_requested_files() {
    let map = SymbolMap {
        files: (0..30)
            .map(|index| {
                file_symbols(
                    &format!("src/file{index:02}.rs"),
                    (30 - index) as f32,
                    vec![entry(&format!("item{index}"), "function", 0)],
                )
            })
            .collect(),
        stats: BuildStats::default(),
    };

    let digest = map.to_digest(20, 5, MAX_DIGEST_CHARS);
    assert!(digest.contains("共 30 个文件"), "{digest}");
    assert!(digest.contains("`src/file19.rs`"), "{digest}");
    assert!(!digest.contains("`src/file20.rs`"), "{digest}");
    assert!(digest.contains("…另有 10 个文件"), "{digest}");
}

#[test]
fn digest_stops_at_the_budget_and_counts_the_rest() {
    let map = SymbolMap {
        files: (0..10)
            .map(|index| {
                file_symbols(
                    &format!("src/file{index}.rs"),
                    (10 - index) as f32,
                    (0..6)
                        .map(|symbol| {
                            entry(&format!("item_{index}_{symbol}"), "function", symbol)
                        })
                        .collect(),
                )
            })
            .collect(),
        stats: BuildStats::default(),
    };

    let digest = map.to_digest(10, 5, 400);
    assert!(digest.chars().count() <= 400, "{digest}");
    let listed = digest.lines().filter(|line| line.starts_with('`')).count();
    assert!(listed > 0 && listed < 10, "{digest}");
    assert!(
        digest.contains(&format!("…另有 {} 个文件", 10 - listed)),
        "{digest}"
    );
}

#[test]
fn digest_handles_zero_limits() {
    let map = SymbolMap {
        files: vec![
            file_symbols("src/a.rs", 3., vec![entry("a", "function", 0)]),
            file_symbols("src/b.rs", 2., vec![entry("b", "function", 0)]),
            file_symbols("src/c.rs", 1., vec![entry("c", "function", 0)]),
        ],
        stats: BuildStats::default(),
    };

    let no_files = map.to_digest(0, 5, MAX_DIGEST_CHARS);
    assert!(
        !no_files.lines().any(|line| line.starts_with("`src/")),
        "{no_files}"
    );
    assert!(no_files.contains("…另有 3 个文件"), "{no_files}");

    let no_symbols = map.to_digest(3, 0, MAX_DIGEST_CHARS);
    assert!(
        no_symbols.lines().any(|line| line == "`src/a.rs`"),
        "{no_symbols}"
    );
}

#[test]
fn outline_shows_directories_representatives_and_dependency_edges() {
    let mut main = file_symbols(
        "src/main.rs",
        1.,
        vec![
            entry("main", "function", 1),
            entry("run", "function", 4),
            entry("Config", "struct", 6),
            entry("helper", "function", 9),
        ],
    );
    main.deps = vec![
        test_rel("src/lib.rs"),
        test_rel("src/a.rs"),
        test_rel("src/b.rs"),
        test_rel("src/c.rs"),
    ];
    let map = SymbolMap {
        files: vec![
            main,
            file_symbols("src/lib.rs", 0.5, vec![entry("library", "function", 2)]),
            file_symbols("tests/it.rs", 0.1, Vec::new()),
        ],
        stats: BuildStats::default(),
    };

    let outline = map.to_outline(MAX_OUTLINE_CHARS);
    assert!(outline.starts_with("## Outline\n"), "{outline}");
    assert!(outline.contains("3 files, 4 dependency edges"), "{outline}");
    assert!(outline.contains("src/\n"), "{outline}");
    assert!(outline.contains("tests/\n"), "{outline}");
    assert!(
        outline.contains("main.rs — function main (2)、function run (5)、struct Config (7)"),
        "{outline}"
    );
    // A fourth symbol and a fourth dependency are summarized, not printed.
    assert!(!outline.contains("helper"), "{outline}");
    assert!(outline.contains("(+1 more)"), "{outline}");
    assert!(outline.contains("→ src/a.rs, src/b.rs, src/c.rs"), "{outline}");
    assert!(outline.contains("it.rs — parsed, but defines nothing"), "{outline}");
}

#[test]
fn outline_stays_within_budget_and_counts_the_rest() {
    let map = SymbolMap {
        files: (0..30)
            .map(|index| {
                file_symbols(
                    &format!("src/file{index:02}.rs"),
                    (30 - index) as f32,
                    vec![entry(&format!("item{index}"), "function", 0)],
                )
            })
            .collect(),
        stats: BuildStats::default(),
    };
    let outline = map.to_outline(400);
    assert!(outline.chars().count() <= 400, "{outline}");
    assert!(outline.contains("… +"), "{outline}");
    assert!(!outline.contains("src/file29.rs"), "{outline}");
}

#[test]
fn working_set_includes_requested_files_their_dependencies_and_missing_paths() {
    let mut main = file_symbols("src/main.rs", 1., vec![entry("main", "function", 1)]);
    main.deps = vec![test_rel("src/lib.rs")];
    let map = SymbolMap {
        files: vec![
            main,
            file_symbols(
                "src/lib.rs",
                0.5,
                vec![entry("library", "function", 2), entry("Helper", "struct", 5)],
            ),
            file_symbols("src/unrelated.rs", 0.1, vec![entry("unused", "function", 0)]),
        ],
        stats: BuildStats::default(),
    };

    let working_set = map.to_working_set(
        &["./src/main.rs".to_owned(), "src/missing.rs".to_owned()],
        MAX_WORKING_SET_CHARS,
    );
    assert!(working_set.starts_with("## Working set\n"), "{working_set}");
    assert!(
        working_set.contains("1 files requested, 1 dependency files included, 1 not in the map"),
        "{working_set}"
    );
    assert!(working_set.contains("`src/main.rs`\n"), "{working_set}");
    assert!(working_set.contains("`src/lib.rs` (dependency)"), "{working_set}");
    assert!(working_set.contains("struct Helper (line 6)"), "{working_set}");
    assert!(working_set.contains("`src/missing.rs` is not in the repository map"), "{working_set}");
    assert!(!working_set.contains("unused"), "{working_set}");
}

#[test]
fn working_set_labels_parsed_files_without_definitions_and_stays_within_budget() {
    let map = SymbolMap {
        files: vec![
            file_symbols("src/empty.rs", 1., Vec::new()),
            file_symbols("src/a.rs", 0.5, vec![entry("a", "function", 0)]),
        ],
        stats: BuildStats::default(),
    };
    let working_set = map.to_working_set(&["src/empty.rs".to_owned()], 300);
    assert!(
        working_set.contains("`src/empty.rs` — parsed, but defines nothing"),
        "{working_set}"
    );
    assert!(working_set.chars().count() <= 300, "{working_set}");
}

#[test]
fn an_empty_map_asks_for_the_repository_map_panel() {
    let digest = SymbolMap::default().to_digest(20, 5, MAX_DIGEST_CHARS);
    assert_eq!(
        digest,
        "这个项目还没有可用的仓库地图（请先在 WuIDE 里打开一次 Repository Map 面板）"
    );
}
