use std::{collections::BTreeMap, sync::Arc};

use path::rel_path::RelPath;

use crate::symbol_map::*;

impl SymbolMap {
    /// Renders the map as markdown for a chat prompt.
    ///
    /// `max_chars` bounds the result so a huge repository cannot blow up the
    /// composer; files are added whole until the budget runs out.
    pub fn to_markdown(&self, max_chars: usize) -> String {
        self.repo_map_markdown(&RepoMapOptions::default(), max_chars)
    }

    /// Renders the first-turn digest: the best-ranked files with a handful of
    /// their definitions each, plus one line saying where the full map lives.
    ///
    /// This is what a fresh conversation can afford to carry, so every entry is
    /// chosen rather than complete: `max_files` bounds the files,
    /// `symbols_per_file` the definitions inside one file (top-level ones
    /// before methods and fields, never locals), and `max_chars` the whole
    /// result. Nothing disappears silently: the files that do not fit are
    /// counted in a last line that points at `repo_map`.
    pub fn to_digest(&self, max_files: usize, symbols_per_file: usize, max_chars: usize) -> String {
        let files: Vec<&FileSymbols> = self.ranked().collect();
        let total = files.len();
        if total == 0 {
            return String::from(
                "这个项目还没有可用的仓库地图（请先在 WuIDE 里打开一次 Repository Map 面板）",
            );
        }

        let shown = max_files.min(total);
        let header = format!(
            "仓库地图摘要（按被引用程度排序，共 {total} 个文件）：这里列出前 {shown} 个，\
             每个最多 {symbols_per_file} 个符号；需要完整或更新内容时调用 `repo_map` 或 `symbols` 工具。"
        );

        // The omitted-files line is reserved before the body is rendered, so
        // adding it never pushes the digest past `max_chars`. The reserve is
        // measured against `total`, the widest count that line can carry.
        let reserve = omitted_note(total).chars().count();
        let budget = max_chars.saturating_sub(header.chars().count() + reserve);
        let (body, written) = render_ranked(&files, 0, shown, budget, |file| {
            digest_line(file, symbols_per_file)
        });

        let mut out = header;
        out.push('\n');
        out.push_str(&body);
        if written < total {
            out.push_str(&omitted_note(total - written));
        }
        out
    }

    /// Renders the L0 outline: the directory tree, up to three representative
    /// definitions per file, and the file's resolved dependency edges.
    ///
    /// This is the cheapest view an agent can ask for. Every row is bounded by
    /// `max_chars`, but directories and their files are kept together as far as
    /// the budget allows, so a cut does not leave a file without its tree.
    pub fn to_outline(&self, max_chars: usize) -> String {
        let edges: usize = self.files.iter().map(|file| file.deps.len()).sum();
        let header = format!(
            "## Outline\n\n{} files, {edges} dependency edges (budget {max_chars} chars).\n",
            self.files.len()
        );
        let reserve = format!("… +{} more files\n", self.files.len())
            .chars()
            .count();
        let budget = max_chars.saturating_sub(header.chars().count() + reserve);
        let mut out = header;
        let mut written = 0;
        let mut used = 0;
        for (line, is_file) in self.outline_rows() {
            let cost = line.chars().count();
            if used + cost > budget && written > 0 {
                break;
            }
            used += cost;
            out.push_str(&line);
            if is_file {
                written += 1;
            }
        }
        let remaining = self.files.len().saturating_sub(written);
        if remaining > 0 {
            out.push_str(&format!("… +{remaining} more files\n"));
        }
        out
    }

    /// The outline's rows: `(line, is_file)`, with directory rows interleaved so
    /// a renderer can count only the files it actually printed.
    fn outline_rows(&self) -> Vec<(String, bool)> {
        #[derive(Default)]
        struct Directory<'a> {
            children: BTreeMap<Arc<str>, Directory<'a>>,
            files: Vec<&'a FileSymbols>,
        }

        let mut root = Directory::default();
        for file in &self.files {
            let displayed = file.rel.display(path::PathStyle::Unix);
            let mut parts: Vec<&str> = displayed.split('/').collect();
            // The last component is the file name; everything before it is a
            // directory the outline has to show.
            parts.pop();
            let mut node = &mut root;
            for part in parts {
                node = node.children.entry(Arc::from(part)).or_default();
            }
            node.files.push(file);
        }

        fn walk(node: &Directory<'_>, depth: usize, rows: &mut Vec<(String, bool)>) {
            let indent = "  ".repeat(depth);
            for (name, child) in &node.children {
                rows.push((format!("{indent}{name}/\n"), false));
                walk(child, depth + 1, rows);
            }
            for file in &node.files {
                let displayed = file.rel.display(path::PathStyle::Unix);
                let name = displayed.rsplit('/').next().unwrap_or(&displayed);
                let mut line = format!("{indent}{name}");
                let representatives = digest_symbols(&file.symbols, OUTLINE_SYMBOLS_PER_FILE);
                if representatives.is_empty() {
                    line.push_str(" — parsed, but defines nothing");
                } else {
                    line.push_str(" — ");
                    line.push_str(
                        &representatives
                            .into_iter()
                            .map(|symbol| {
                                format!("{} {} ({})", symbol.kind, symbol.name, symbol.row + 1)
                            })
                            .collect::<Vec<_>>()
                            .join("、"),
                    );
                }
                if !file.deps.is_empty() {
                    let mut targets: Vec<String> = file
                        .deps
                        .iter()
                        .map(|dep| dep.display(path::PathStyle::Unix).into_owned())
                        .collect();
                    targets.sort_unstable();
                    let extra = targets.len().saturating_sub(OUTLINE_SYMBOLS_PER_FILE);
                    targets.truncate(OUTLINE_SYMBOLS_PER_FILE);
                    line.push_str(" → ");
                    line.push_str(&targets.join(", "));
                    if extra > 0 {
                        line.push_str(&format!(" (+{extra} more)"));
                    }
                }
                line.push('\n');
                rows.push((line, true));
            }
        }

        let mut rows = Vec::new();
        walk(&root, 0, &mut rows);
        rows
    }

    /// Renders the L1 working set: full symbols for the requested files, then
    /// the definitions of the files their resolved imports point at.
    ///
    /// `paths` are project-relative; the IDE supplies the open and dirty buffers
    /// when the agent has not passed an explicit list. Diagnostics are rendered
    /// by the MCP server, which reads the diagnostics snapshot Rust writes for
    /// the Problems panel.
    pub fn to_working_set(&self, paths: &[String], max_chars: usize) -> String {
        let mut chosen: Vec<&FileSymbols> = Vec::new();
        let mut missing: Vec<String> = Vec::new();
        for requested in paths {
            let wanted = normalized_requested_path(requested);
            if wanted.is_empty() {
                continue;
            }
            if let Some(file) = self.files.iter().find(|file| {
                let displayed = file.rel.display(path::PathStyle::Unix);
                displayed.as_ref() == wanted
                    || displayed.as_ref().ends_with(&format!("/{wanted}"))
            }) {
                if !chosen.iter().any(|chosen| chosen.rel == file.rel) {
                    chosen.push(file);
                }
            } else if !missing.contains(&wanted) {
                missing.push(wanted);
            }
        }
        let explicit = chosen.len();
        let dependency_targets: Vec<Arc<RelPath>> = chosen[..explicit]
            .iter()
            .flat_map(|file| file.deps.iter().cloned())
            .collect();
        for target in dependency_targets {
            if chosen.iter().any(|chosen| chosen.rel == target) {
                continue;
            }
            if let Some(file) = self.files.iter().find(|file| file.rel == target) {
                chosen.push(file);
            }
        }
        let dependencies = chosen.len().saturating_sub(explicit);
        let header = format!(
            "## Working set\n\n{explicit} files requested, {dependencies} dependency files \
             included, {} not in the map (budget {max_chars} chars).\n",
            missing.len()
        );
        let reserve = format!("… +{} more files\n", chosen.len() + missing.len())
            .chars()
            .count();
        let framing = header.chars().count() + reserve;
        let budget = max_chars.saturating_sub(framing);
        let mut out = header;
        let mut written = 0;
        let mut used = 0;
        for (index, file) in chosen.iter().enumerate() {
            let block = working_set_file_block(file, index >= explicit);
            let cost = block.chars().count();
            if used + cost > budget && written > 0 {
                break;
            }
            used += cost;
            out.push_str(&block);
            written += 1;
        }
        for path in &missing {
            let line = format!("\n`{path}` is not in the repository map; call `symbols` for it.\n");
            let cost = line.chars().count();
            if used + cost > budget && written > 0 {
                break;
            }
            used += cost;
            out.push_str(&line);
            written += 1;
        }
        let remaining = (chosen.len() + missing.len()).saturating_sub(written);
        if remaining > 0 {
            out.push_str(&format!("… +{remaining} more files\n"));
        }
        out
    }

    /// Renders the paged, top-level-first repository map.
    ///
    /// `limit` and `offset` page over the files that define something; it is an
    /// upper bound, because the character budget can end the page earlier, and
    /// the header then says the budget did it. The budget covers the whole
    /// page — header, notes, body and the list of files left out — because a
    /// list of every omitted path can cost more than the body it describes.
    /// What still does not fit is summarized in one line.
    pub fn repo_map_markdown(&self, options: &RepoMapOptions, max_chars: usize) -> String {
        let files: Vec<&FileSymbols> = self.ranked().collect();
        let total = files.len();
        let start = options.offset.min(total);
        let end = start.saturating_add(options.limit).min(total);

        if total == 0 {
            return String::from(
                "## Repository map\n\nNo definitions were found in this repository.\n",
            );
        }

        // The body is measured against what the framing and the omitted list
        // leave behind, so shrinking the body never overshoots the budget.
        let mut body_budget = max_chars;
        let mut attempts = 0;
        let (head, body, written, reserve_len) = loop {
            let (body, written) = render_ranked(&files, start, end, body_budget, |file| {
                self.file_block(file, options)
            });
            let head = self.page_head(written, start, end, total, options.offset);
            let reserve_len = self
                .page_tail_reserve(written, start, end, total, options)
                .chars()
                .count();
            let used = head.chars().count() + body.chars().count() + reserve_len;
            // A page always keeps its first file, so a budget too small for the
            // framing alone cannot be satisfied and is left as best effort.
            if used <= max_chars || written <= start + 1 || attempts >= 8 {
                break (head, body, written, reserve_len);
            }
            body_budget = body_budget.saturating_sub((used - max_chars).max(1));
            attempts += 1;
        };

        let mut out = head;
        out.push_str(&body);
        // The whole tail is reserved before any path is printed, so the list can
        // only use what the header, the body and the trailing notes leave.
        let mut room = max_chars.saturating_sub(out.chars().count() + reserve_len);
        let skipped = total.saturating_sub(written);
        if skipped > 0 {
            out.push_str(&omitted_files_header(skipped));
            // Show whole paths while they fit, never more than
            // `omitted_path_limit`, and name the rest in one line.
            let mut shown = 0;
            for file in files[written..]
                .iter()
                .take(omitted_path_limit(options.limit))
            {
                let line = format!("{}\n", file.rel.display(path::PathStyle::Unix));
                let cost = line.chars().count();
                if cost > room {
                    break;
                }
                room -= cost;
                out.push_str(&line);
                shown += 1;
            }
            if shown < skipped {
                out.push_str(&more_omitted_line(skipped - shown));
            }
        }
        if written > start && written == end {
            out.push_str(&next_page_line(written, options.limit));
        }
        if options.include_locals {
            out.push_str("\nIncludes local variables.\n");
        }
        out
    }

    /// Everything before the body: the header, the ordering note and the count
    /// of files the scan could not index.
    ///
    /// `offset` is the caller's, unsatuated: an offset at or past `total` would
    /// otherwise print `showing 1515–1514 of 1514 files`, a range that runs
    /// backwards. That page is empty, so it says so and names the largest offset
    /// that is not.
    fn page_head(
        &self,
        written: usize,
        start: usize,
        end: usize,
        total: usize,
        offset: usize,
    ) -> String {
        let mut header = if start >= total {
            format!(
                "showing 0 of {total} files (offset {offset} is past the end; \
                 use an offset below {total})"
            )
        } else {
            format!(
                "showing {}–{written} of {total} files with definitions",
                start + 1
            )
        };
        // Only the budget needs an explanation: a page cut by `limit` is the
        // page the caller asked for, and the paging hint below covers it.
        if written < end {
            header.push_str(&format!(
                " (output budget reached; use offset={written} for the next page, or call \
                 symbols(path) for one file)"
            ));
        }
        let mut head = format!(
            "## Repository map\n\n{header}.\n{}\n",
            self.order_description()
        );
        for note in self.coverage_notes(total) {
            head.push_str(&note);
            head.push('\n');
        }
        head
    }

    /// Everything after the body, with the widest "+N more omitted" line its
    /// `skipped` count can produce, so the body budget never eats that room.
    fn page_tail_reserve(
        &self,
        written: usize,
        start: usize,
        end: usize,
        total: usize,
        options: &RepoMapOptions,
    ) -> String {
        let mut tail = String::new();
        let skipped = total.saturating_sub(written);
        if skipped > 0 {
            tail.push_str(&omitted_files_header(skipped));
            tail.push_str(&more_omitted_line(skipped));
        }
        if written > start && written == end {
            tail.push_str(&next_page_line(written, options.limit));
        }
        if options.include_locals {
            tail.push_str("\nIncludes local variables.\n");
        }
        tail
    }

    /// Honest coverage for the whole build: how many candidates became map
    /// entries, why the rest did not, and what never became a candidate at all.
    ///
    /// A page that lists 40 files out of thousands would otherwise look
    /// complete. The parsed count and the number of files with definitions are
    /// different measures; naming both keeps the coverage line from looking
    /// like it contradicts the page's "files with definitions" total.
    fn coverage_notes(&self, total: usize) -> Vec<String> {
        let stats = &self.stats;
        let mut notes = Vec::new();
        if stats.considered > 0 {
            let mut reasons = Vec::new();
            if stats.unsupported > 0 {
                reasons.push(format!("{} unsupported language", stats.unsupported));
            }
            if stats.too_large > 0 {
                reasons.push(format!(
                    "{} over {} KiB",
                    stats.too_large,
                    MAX_FILE_BYTES / 1024
                ));
            }
            if stats.over_budget > 0 {
                reasons.push(format!("{} over the byte budget", stats.over_budget));
            }
            if stats.file_limit > 0 {
                reasons.push(format!(
                    "{} beyond the {MAX_FILES}-file limit",
                    stats.file_limit
                ));
            }
            if stats.unreadable > 0 {
                reasons.push(format!("{} unreadable", stats.unreadable));
            }
            let reasons = if reasons.is_empty() {
                String::new()
            } else {
                format!(" ({})", reasons.join(", "))
            };
            notes.push(format!(
                "Parsed {} / {} candidate files{reasons}; {} with definitions.",
                stats.parsed, stats.considered, total
            ));
        }
        let mut excluded = Vec::new();
        if stats.vendored_skipped > 0 {
            excluded.push(format!(
                "{} vendored or generated paths",
                stats.vendored_skipped
            ));
        }
        if !excluded.is_empty() {
            notes.push(format!(
                "Excluded before scanning: {}.",
                excluded.join(", ")
            ));
        }
        notes
    }

    fn file_block(&self, file: &FileSymbols, options: &RepoMapOptions) -> String {
        let mut block = format!(
            "\n`{}` (in {} / out {} / deps {}, {} lines)\n",
            file.rel.display(path::PathStyle::Unix),
            file.in_degree,
            file.out_degree,
            file.dep_in_degree,
            file.lines
        );
        if options.files_only {
            return block;
        }
        let visible: Vec<SymbolEntry> = file
            .symbols
            .iter()
            .filter(|symbol| options.include_locals || !symbol.local)
            .cloned()
            .collect();
        let kept = visible.len().min(MAX_SYMBOLS_PER_FILE_IN_MARKDOWN);
        // Locals were filtered above; the tree renderer must not filter again.
        for line in symbol_tree_lines(&visible[..kept], true) {
            block.push_str(&line);
            block.push('\n');
        }
        if kept < visible.len() {
            block.push_str(&format!("… +{} more symbols\n", visible.len() - kept));
        }
        block
    }

    /// The map as JSON for the clipboard export and the on-disk snapshot: one
    /// entry per file that has definitions, best-ranked first, with one-based
    /// line numbers and the same field names the snapshot uses.
    pub fn json_entries(&self) -> Vec<serde_json::Value> {
        self.ranked().map(file_json).collect()
    }
}

/// Renders whole file blocks in rank order until `max_chars` runs out.
///
/// Shared by the full map and the digest: both walk the ranked files and both
/// keep the first block even when it alone exceeds the budget, so a tiny budget
/// still names the best-ranked file instead of returning nothing. Returns the
/// body and the absolute index just past the last file it holds.
fn render_ranked(
    files: &[&FileSymbols],
    start: usize,
    end: usize,
    max_chars: usize,
    mut render: impl FnMut(&FileSymbols) -> String,
) -> (String, usize) {
    let mut body = String::new();
    let mut budget = max_chars;
    let mut written = start;
    for file in &files[start..end] {
        let block = render(file);
        let cost = block.chars().count();
        if cost > budget && written > start {
            break;
        }
        budget = budget.saturating_sub(cost);
        body.push_str(&block);
        written += 1;
    }
    (body, written)
}

/// The line that opens the list of files a page left out.
fn omitted_files_header(skipped: usize) -> String {
    format!("\nOmitted files ({skipped}, paths only):\n")
}

/// The line that closes a page when even the omitted paths did not all fit.
fn more_omitted_line(remaining: usize) -> String {
    format!("… +{remaining} more omitted (call files_only or raise offset to list them)\n")
}

/// The paging hint for a page that `limit`, not the budget, ended.
fn next_page_line(written: usize, limit: usize) -> String {
    format!("\nNext page: offset={written}, limit={limit}.\n")
}

/// The line a digest ends with when something was left out.
fn omitted_note(omitted: usize) -> String {
    format!("…另有 {omitted} 个文件，调用 `repo_map` 查看\n")
}

/// One digest line: the file, then its chosen definitions.
fn digest_line(file: &FileSymbols, symbols_per_file: usize) -> String {
    let mut line = format!("`{}`", file.rel.display(path::PathStyle::Unix));
    let symbols: Vec<String> = digest_symbols(&file.symbols, symbols_per_file)
        .into_iter()
        .map(|symbol| format!("{} {} ({})", symbol.kind, symbol.name, symbol.row + 1))
        .collect();
    if !symbols.is_empty() {
        line.push_str(" — ");
        line.push_str(&symbols.join("、"));
    }
    line.push('\n');
    line
}

/// Accepts both the project-relative paths the IDE writes and the `./`-prefixed
/// spellings an agent copies out of a tool result.
fn normalized_requested_path(path: &str) -> String {
    path.trim()
        .replace('\\', "/")
        .trim_start_matches("./")
        .trim_end_matches('/')
        .to_owned()
}

/// One file of the working set. Dependency files are named as such, so an agent
/// can tell which definitions it asked for and which came from an import.
fn working_set_file_block(file: &FileSymbols, dependency: bool) -> String {
    let mut block = format!("\n`{}`", file.rel.display(path::PathStyle::Unix));
    if dependency {
        block.push_str(" (dependency)");
    }
    if file.symbols.is_empty() {
        block.push_str(" — parsed, but defines nothing\n");
        return block;
    }
    block.push('\n');
    let visible: Vec<SymbolEntry> = file
        .symbols
        .iter()
        .filter(|symbol| !symbol.local)
        .cloned()
        .collect();
    let kept = visible.len().min(MAX_SYMBOLS_PER_FILE_IN_MARKDOWN);
    // Locals were filtered above; the tree renderer must not filter again.
    for line in symbol_tree_lines(&visible[..kept], true) {
        block.push_str(&line);
        block.push('\n');
    }
    if kept < visible.len() {
        block.push_str(&format!(
            "… +{} more symbols (call `symbols` for this file)\n",
            visible.len() - kept
        ));
    }
    block
}

/// The definitions a digest shows for one file.
///
/// Locals bury the structure of a real C and C++ file, so they never appear
/// here. Top-level definitions come first, methods and fields after them, and
/// each group keeps the file's own line order.
fn digest_symbols(symbols: &[SymbolEntry], limit: usize) -> Vec<&SymbolEntry> {
    let mut chosen: Vec<&SymbolEntry> = symbols.iter().filter(|symbol| !symbol.local).collect();
    chosen.sort_by_key(|symbol| digest_tier(&symbol.kind));
    chosen.truncate(limit);
    chosen
}

/// Whether a definition describes the file rather than a detail inside one
/// type. Kinds are already normalized by `classify_kind`.
fn digest_tier(kind: &str) -> u8 {
    match kind {
        "function" | "class" | "struct" | "enum" | "macro" | "constant" | "trait" | "interface"
        | "module" | "type" => 0,
        _ => 1,
    }
}

/// What a rendering of the map includes, mirrored by the bundled MCP server.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RepoMapOptions {
    pub limit: usize,
    pub offset: usize,
    pub files_only: bool,
    pub include_locals: bool,
}

impl Default for RepoMapOptions {
    fn default() -> Self {
        Self {
            limit: 40,
            offset: 0,
            files_only: false,
            include_locals: false,
        }
    }
}

/// One file as the snapshot and the clipboard export describe it.
pub fn file_json(file: &FileSymbols) -> serde_json::Value {
    serde_json::json!({
        "path": file.rel.display(path::PathStyle::Unix),
        "rank": (file.rank * 10_000.0).round() / 10_000.0,
        "size": file.size,
        "lines": file.lines,
        "in": file.in_degree,
        "out": file.out_degree,
        "deps": file.dep_in_degree,
        "dep_paths": file
            .deps
            .iter()
            .map(|dep| dep.display(path::PathStyle::Unix))
            .collect::<Vec<_>>(),
        "symbols": file.symbols.iter().map(symbol_json).collect::<Vec<_>>(),
    })
}

pub fn symbol_json(symbol: &SymbolEntry) -> serde_json::Value {
    serde_json::json!({
        "name": symbol.name,
        "line": symbol.row + 1,
        "kind": symbol.kind,
        "owner": symbol.owner,
        "depth": symbol.depth,
        "access": symbol.access,
        "signature": symbol.signature,
        "local": symbol.local,
    })
}

/// One rendered line of a file's symbol tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SymbolLine {
    /// A C++ access label such as `public:`.
    Access {
        depth: u32,
        access: Arc<str>,
    },
    Symbol(SymbolEntry),
    /// A run of variables summarized as `variable x5 (lines 7–19)`.
    Folded {
        depth: u32,
        kind: Arc<str>,
        count: usize,
        first_row: u32,
        last_row: u32,
    },
}

/// Whether a symbol is the kind that folds into a "variable xN" summary.
///
/// Only variables fold: a struct's fields are its layout, and collapsing them
/// would hide the names a reader needs.
fn folds_when_repeated(kind: &str) -> bool {
    kind == "variable"
}

/// Groups a file's symbols into the lines the panel and the agent both read:
/// locals are dropped unless `include_locals` is set, members of a type sit
/// under their C++ access label, and a run of three or more consecutive
/// variables in one scope becomes a single summary line, so a struct with
/// twenty fields does not bury the methods around it.
pub fn symbol_lines(symbols: &[SymbolEntry], include_locals: bool) -> Vec<SymbolLine> {
    let visible: Vec<&SymbolEntry> = symbols
        .iter()
        .filter(|symbol| include_locals || !symbol.local)
        .collect();
    let mut lines = Vec::with_capacity(visible.len());
    let mut last_access: Option<(Option<Arc<str>>, Option<Arc<str>>, u32)> = None;
    let mut index = 0;
    while index < visible.len() {
        let symbol = visible[index];
        let access_key = (symbol.owner.clone(), symbol.access.clone(), symbol.depth);
        if symbol.access.is_some() && last_access.as_ref() != Some(&access_key) {
            if let Some(access) = &symbol.access {
                lines.push(SymbolLine::Access {
                    depth: symbol.depth.saturating_sub(1),
                    access: access.clone(),
                });
            }
        }
        last_access = Some(access_key);

        let mut run_end = index + 1;
        if folds_when_repeated(&symbol.kind) {
            while run_end < visible.len() {
                let next = visible[run_end];
                if next.kind != symbol.kind
                    || next.owner != symbol.owner
                    || next.access != symbol.access
                    || next.local != symbol.local
                {
                    break;
                }
                run_end += 1;
            }
        }
        if run_end - index >= 3 {
            lines.push(SymbolLine::Folded {
                depth: symbol.depth,
                kind: symbol.kind.clone(),
                count: run_end - index,
                first_row: symbol.row,
                last_row: visible[run_end - 1].row,
            });
        } else {
            for symbol in &visible[index..run_end] {
                lines.push(SymbolLine::Symbol((*symbol).clone()));
            }
        }
        index = run_end;
    }
    lines
}

/// Renders [`symbol_lines`] as markdown bullets.
pub fn symbol_tree_lines(symbols: &[SymbolEntry], include_locals: bool) -> Vec<String> {
    symbol_lines(symbols, include_locals)
        .into_iter()
        .map(|line| match line {
            SymbolLine::Access { depth, access } => {
                format!("{}- `{access}:`", "  ".repeat(depth as usize))
            }
            SymbolLine::Symbol(symbol) => {
                format!("{}- {symbol}", "  ".repeat(symbol.depth as usize))
            }
            SymbolLine::Folded {
                depth,
                kind,
                count,
                first_row,
                last_row,
            } => format!(
                "{}- {kind} x{count} (lines {}–{})",
                "  ".repeat(depth as usize),
                first_row + 1,
                last_row + 1
            ),
        })
        .collect()
}

#[cfg(test)]
#[path = "symbol_map_render_tests.rs"]
mod tests;
