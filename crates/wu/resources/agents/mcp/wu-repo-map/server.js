#!/usr/bin/env node
// Wu's repository map and LSP diagnostics for Pi, served over MCP on stdio.
//
// The IDE writes one snapshot per project root into
// `<PI_CODING_AGENT_DIR>/repo-maps/<project-key>.json` and
// `<PI_CODING_AGENT_DIR>/diagnostics/<project-key>.json`; this server reads the
// ones belonging to its working directory. No IPC, no third-party packages:
// Pi runs us inside the project, so the directory itself is the contract.
//
// `@ts-check` turns the JSDoc below into a checked contract without a build
// step; run `script/check-mcp-types` to verify it.
// @ts-check
"use strict";

const { createHash } = require("node:crypto");
const {
  existsSync,
  mkdirSync,
  readFileSync,
  readdirSync,
  realpathSync,
  statSync,
  writeFileSync,
} = require("node:fs");
const { dirname, isAbsolute, join, relative, resolve, sep } = require("node:path");
const { createInterface } = require("node:readline");

const SNAPSHOT_VERSION = 2;
const LEGACY_SNAPSHOT_VERSION = 1;
const DEFAULT_FILE_LIMIT = 40;
const MAX_FILE_LIMIT = 400;
// Mirrors `repo_wiki::symbol_map::MAX_SYMBOLS_PER_FILE_IN_MARKDOWN`: a file with
// hundreds of definitions is summarized after its first few, and `symbols`
// returns the rest.
const MAX_SYMBOLS_PER_FILE = 40;
// Mirrors `repo_wiki::symbol_map::MAX_OMITTED_PATHS` and
// `MAX_OMITTED_PATHS_SMALL`: the list of files a page left out is summarized
// after this many names, so it cannot outgrow the map, and a page that asked
// for very few files gets the smaller list.
const MAX_OMITTED_PATHS = 20;
const MAX_OMITTED_PATHS_SMALL = 10;
// Mirrors `repo_wiki::symbol_map::MAX_FILES`: the file count one build indexes.
const MAX_FILES = 3000;
// Mirrors `repo_wiki::symbol_map::MAX_FILE_BYTES`: the largest file one build
// parses. Only used to name the cap in the coverage line.
const MAX_FILE_BYTES = 1024 * 1024;
// Mirrors `repo_wiki::symbol_map::VENDORED_DIRS`: used only to explain why a
// path is absent from the snapshot, since the IDE excludes it while scanning.
const VENDORED_DIRS = new Set([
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
]);
const DIAGNOSTICS_SNAPSHOT_VERSION = 1;
const DEFAULT_DIAGNOSTICS_LIMIT = 50;
const MAX_DIAGNOSTICS_LIMIT = 500;
const DEFAULT_SEARCH_LIMIT = 50;
const MAX_SEARCH_LIMIT = 500;
// A walk over a large checkout is bounded twice: by file count and by the size
// of any one file, so one generated file cannot stall a search.
const MAX_SEARCH_FILES = 5000;
const MAX_SEARCH_LINE_CHARS = 240;
const DIAGNOSTIC_SEVERITIES = new Set(["error", "warning", "info"]);
// Only a fallback for snapshots written before `max_chars` existed; the IDE
// records the real budget in the snapshot so both sides render identically.
const FALLBACK_MAX_CHARS = 48_000;
const FOLD_THRESHOLD = 3;
// The three explicit context levels. Mirrors the budgets in
// `repo_wiki::symbol_map::{MAX_OUTLINE_CHARS, MAX_WORKING_SET_CHARS}`; `full`
// keeps the original paged rendering and its 40k-character budget.
const MAX_OUTLINE_CHARS = 2_000;
const MAX_WORKING_SET_CHARS = 8_000;
const OUTLINE_SYMBOLS_PER_FILE = 3;
const WORKING_SET_VERSION = 1;
const MAX_WORKING_SET_DIAGNOSTICS = 50;
const REPO_MAP_LEVELS = new Set(["outline", "working_set", "full"]);

const NO_SNAPSHOT =
  "No repository map snapshot is available yet. Ask the user to open the Repository Map " +
  "panel in Wu so the IDE can build one, then call this tool again.";
const STALE_SNAPSHOT =
  "The repository map snapshot cannot be read. Ask the user to refresh the Repository Map " +
  "panel in Wu, then call this tool again.";
const LEGACY_SNAPSHOT =
  "This snapshot was written by an older Wu build, so it has no signatures, access levels or " +
  "reference counts. Ask the user to open the Repository Map panel in Wu to rebuild it.";
const NO_DIAGNOSTICS_SNAPSHOT =
  "No diagnostics snapshot is available yet. Ask the user to open the Problems panel in Wu " +
  "(or trigger a diagnostic) so the IDE can write one, then call this tool again.";
const STALE_DIAGNOSTICS_SNAPSHOT =
  "The diagnostics snapshot cannot be read, probably because Wu wrote it in a different " +
  "format. Ask the user to open the Problems panel in Wu to refresh it, then call again.";
const DIAGNOSTICS_REFRESH_REQUESTED =
  "The diagnostics snapshot is stale, so Wu has been asked to refresh it. Call `diagnostics` " +
  "again in a moment to read the fresh list.";

// The IDE prints its repository's scaled cap in `order`; a fallback snapshot
// has no repository size to scale from, so it names the rule without a number.
const DEFAULT_ORDER =
  "Order: referencing fan-in (desc), then IDF-weighted reference PageRank (desc), then path. " +
  "`in N` counts distinct files that reference a definition this file owns, ignoring names " +
  "shared by too many files; `out M` counts the files this one references under the same rule; " +
  "`deps N` counts the files whose `mod`, `use`, `#include` or relative `import` resolves to this " +
  "one, so it is a certain dependency rather than a shared name.";

// Languages the IDE can index; used only to explain why a path is missing.
const SOURCE_EXTENSIONS = new Set([
  ".c",
  ".cc",
  ".cpp",
  ".cs",
  ".cxx",
  ".go",
  ".h",
  ".hh",
  ".hpp",
  ".hxx",
  ".java",
  ".js",
  ".jsx",
  ".kt",
  ".mjs",
  ".py",
  ".rb",
  ".rs",
  ".ts",
  ".tsx",
]);

// Shapes of the two JSON snapshots the IDE writes. They are the contract with
// Rust: `repo_wiki::symbol_map::{file_json, symbol_json}` fills `files`, and
// `repo_wiki::snapshot::to_json` / `project::diagnostics_snapshot::to_json` fill
// the documents. `server.test.js` checks the shared fixture against
// `SnapshotDocV2`, so a field renamed on either side fails `tsc` here instead of
// rendering a page with that field silently missing.

/**
 * @typedef {"error" | "warning" | "info"} Severity
 */

/**
 * One symbol as `repo_wiki::symbol_map::symbol_json` writes it. Version 1
 * snapshots carry only `name`, `line` and `kind`.
 * @typedef {object} SnapshotSymbol
 * @property {string} name
 * @property {number} line One-based, because the agent opens files by line.
 * @property {string} kind
 * @property {string | null} [owner]
 * @property {number} [depth]
 * @property {string | null} [access]
 * @property {string | null} [signature]
 * @property {boolean} [local]
 */

/**
 * One `files` entry as `repo_wiki::symbol_map::file_json` writes it. Version 1
 * snapshots have neither the counts nor `deps`, which is why they stay optional.
 * @typedef {object} SnapshotFile
 * @property {string} path
 * @property {number} [rank]
 * @property {number} [size]
 * @property {number} [lines]
 * @property {number} [in]
 * @property {number} [out]
 * @property {number} [deps]
 * @property {string[]} [dep_paths] Resolved import targets, added after v2.
 * @property {SnapshotSymbol[]} symbols
 */

/**
 * `stats` from `repo_wiki::snapshot::to_json`; one `json!` writes all eight.
 * @typedef {object} SnapshotStats
 * @property {number} considered
 * @property {number} parsed
 * @property {number} too_large
 * @property {number} unsupported
 * @property {number} unreadable
 * @property {number} over_budget
 * @property {number} file_limit
 * @property {number} vendored_skipped
 */

/**
 * The repository map snapshot. Fields a version 1 file lacks stay optional,
 * because this type describes what the renderer tolerates, not only what the
 * current writer emits.
 * @typedef {object} SnapshotDoc
 * @property {number} version
 * @property {string} [project]
 * @property {string} [generated_at]
 * @property {string} [order]
 * @property {number} [max_chars]
 * @property {SnapshotStats} [stats]
 * @property {SnapshotFile[]} files
 * @property {string[]} [empty_files]
 */

/**
 * The version 2 document `repo_wiki::snapshot::to_json` emits, with every field
 * present. `dep_paths` was added without bumping the version, so it stays
 * optional even here. Only the test's contract check uses this type.
 * @typedef {Omit<Required<SnapshotFile>, "dep_paths"> & { dep_paths?: string[] }} CurrentSnapshotFile
 * @typedef {Required<SnapshotDoc> & { files: CurrentSnapshotFile[] }} SnapshotDocV2
 */

/**
 * One `items` entry from `project::diagnostics_snapshot::to_json`, already
 * one-based and project-relative.
 * @typedef {object} DiagnosticItem
 * @property {string} path
 * @property {number} line
 * @property {number} column
 * @property {Severity} severity
 * @property {string} code
 * @property {string} message
 * @property {string} source
 */

/**
 * The diagnostics snapshot; `truncated` is written only when the IDE capped it.
 * @typedef {object} DiagnosticsDoc
 * @property {number} version
 * @property {string} [project]
 * @property {string} [generated_at]
 * @property {DiagnosticItem[]} items
 * @property {boolean} [truncated]
 */

/**
 * The optional document the repo map panel writes: open and dirty paths plus
 * the level the user chose in the IDE. Missing files are an empty working set,
 * not an error, so a fresh checkout still gets the default `full` map.
 * @typedef {object} WorkingSetDoc
 * @property {number} version
 * @property {string[]} open
 * @property {string[]} dirty
 * @property {"outline" | "working_set" | "full"} [level]
 */

/** @typedef {"outline" | "working_set" | "full"} RepoMapLevel */

/**
 * The page `repo_map` asks for.
 * @typedef {object} RepoMapOptions
 * @property {number} limit
 * @property {number} offset
 * @property {boolean} [filesOnly]
 * @property {boolean} [includeLocals]
 * @property {boolean} [legacy]
 */

/**
 * The page `symbols` asks for.
 * @typedef {object} SymbolOptions
 * @property {boolean} [includeLocals]
 * @property {boolean} [legacy]
 */

/**
 * The filter `diagnostics` asks for.
 * @typedef {object} DiagnosticsOptions
 * @property {string} [path]
 * @property {Severity} [severity]
 * @property {number} limit
 */

/**
 * The filter `search` asks for.
 * @typedef {object} SearchOptions
 * @property {string} query
 * @property {string} path Project-relative directory to search, or empty for all.
 * @property {number} limit
 */

/**
 * One working-tree match: `line` is zero for a file-name match.
 * @typedef {object} SearchMatch
 * @property {string} path
 * @property {number} line
 * @property {string} text
 */

/**
 * @typedef {object} SearchOutcome
 * @property {SearchMatch[]} matches
 * @property {number} filesScanned
 * @property {boolean} filesCapped
 * @property {boolean} resultsCapped
 */

/**
 * A loaded snapshot, or the message saying why there is none. Callers split on
 * `"error" in loaded`, which is what narrows the union to the snapshot.
 * @typedef {{doc: SnapshotDoc, legacy: boolean} | {error: string}} LoadedSnapshot
 */

/**
 * @typedef {{doc: DiagnosticsDoc} | {error: string}} LoadedDiagnostics
 */

/** @typedef {{content: {type: "text", text: string}[]}} TextResult */

/**
 * One JSON-RPC message on stdin. Everything is optional because it arrives as
 * untrusted JSON; the handlers check what they use.
 * @typedef {object} RpcRequest
 * @property {string} [jsonrpc]
 * @property {string | number | null} [id]
 * @property {string} [method]
 * @property {{name?: string, arguments?: Record<string, unknown>, protocolVersion?: string}} [params]
 */

// Must match `repo_wiki::snapshot::project_key`: forward slashes, no trailing
// slash, lowercased on Windows, first 16 hex digits of SHA-256.
/** @param {unknown} root @returns {string} */
function projectKey(root) {
  let path = String(root).replace(/\\/g, "/");
  while (path.length > 1 && path.endsWith("/")) path = path.slice(0, -1);
  if (process.platform === "win32") path = path.toLowerCase();
  return createHash("sha256").update(path, "utf8").digest("hex").slice(0, 16);
}

/** @returns {string | null} */
function snapshotPath() {
  const agentDir = process.env.PI_CODING_AGENT_DIR;
  if (!agentDir) return null;
  return join(agentDir, "repo-maps", `${projectKey(process.cwd())}.json`);
}

// Same key, same directory scheme as the repository map, so both snapshots for
// one project sit next to each other.
/** @returns {string | null} */
function diagnosticsSnapshotPath() {
  const agentDir = process.env.PI_CODING_AGENT_DIR;
  if (!agentDir) return null;
  return join(agentDir, "diagnostics", `${projectKey(process.cwd())}.json`);
}

// Same directory, different extension: Wu watches `diagnostics/` and answers a
// `<project-key>.refresh` marker by rewriting the snapshots and removing it.
// The timestamp is Wu's expiry check: a marker left behind with no project
// open is ignored and swept on the next start, not acted on minutes later.
/** @returns {string | null} */
function diagnosticsRefreshPath() {
  const agentDir = process.env.PI_CODING_AGENT_DIR;
  if (!agentDir) return null;
  return join(agentDir, "diagnostics", `${projectKey(process.cwd())}.refresh`);
}

/** @returns {boolean} */
function requestDiagnosticsRefresh() {
  const path = diagnosticsRefreshPath();
  if (!path) return false;
  try {
    mkdirSync(dirname(path), { recursive: true });
    writeFileSync(path, `${Date.now()}\n`);
    return true;
  } catch {
    return false;
  }
}

/** @returns {LoadedSnapshot} */
function loadSnapshot() {
  const path = snapshotPath();
  if (!path) return { error: NO_SNAPSHOT };

  let text;
  try {
    text = readFileSync(path, "utf8");
  } catch {
    return { error: NO_SNAPSHOT };
  }

  /** @type {SnapshotDoc} */
  let doc;
  try {
    doc = JSON.parse(text);
  } catch {
    return { error: STALE_SNAPSHOT };
  }
  if (!doc || !Array.isArray(doc.files)) {
    return { error: STALE_SNAPSHOT };
  }
  // Version 1 keeps working with the fields it has; anything newer than this
  // server understands would render fields it does not know about.
  if (doc.version === LEGACY_SNAPSHOT_VERSION) {
    return { doc, legacy: true };
  }
  if (doc.version !== SNAPSHOT_VERSION) {
    return { error: STALE_SNAPSHOT };
  }
  return { doc, legacy: false };
}

/** @returns {LoadedDiagnostics} */
function loadDiagnosticsSnapshot() {
  const path = diagnosticsSnapshotPath();
  if (!path) return { error: NO_DIAGNOSTICS_SNAPSHOT };

  let text;
  try {
    text = readFileSync(path, "utf8");
  } catch {
    return { error: NO_DIAGNOSTICS_SNAPSHOT };
  }

  /** @type {DiagnosticsDoc} */
  let doc;
  try {
    doc = JSON.parse(text);
  } catch {
    return { error: STALE_DIAGNOSTICS_SNAPSHOT };
  }
  if (!doc || !Array.isArray(doc.items)) {
    return { error: STALE_DIAGNOSTICS_SNAPSHOT };
  }
  if (doc.version !== DIAGNOSTICS_SNAPSHOT_VERSION) {
    return { error: STALE_DIAGNOSTICS_SNAPSHOT };
  }
  return { doc };
}

/** @returns {string | null} */
function workingSetPath() {
  const agentDir = process.env.PI_CODING_AGENT_DIR;
  if (!agentDir) return null;
  return join(agentDir, "working-set", `${projectKey(process.cwd())}.json`);
}

/**
 * The IDE's hint about which files the agent is working on. A missing, invalid
 * or old document simply means no hint: `paths` from the agent or `full` wins.
 * @returns {WorkingSetDoc}
 */
function loadWorkingSet() {
  /** @type {WorkingSetDoc} */
  const empty = { version: WORKING_SET_VERSION, open: [], dirty: [] };
  const path = workingSetPath();
  if (!path) return empty;
  let text;
  try {
    text = readFileSync(path, "utf8");
  } catch {
    return empty;
  }
  /** @type {WorkingSetDoc} */
  let doc;
  try {
    doc = JSON.parse(text);
  } catch {
    return empty;
  }
  if (
    !doc ||
    doc.version !== WORKING_SET_VERSION ||
    !Array.isArray(doc.open) ||
    !Array.isArray(doc.dirty)
  ) {
    return empty;
  }
  return doc;
}

/**
 * Dirty buffers first, then the rest of the open ones, deduplicated. Both come
 * from the IDE's buffers, so they are project-relative already.
 * @param {WorkingSetDoc} doc
 * @returns {string[]}
 */
function workingSetPaths(doc) {
  /** @type {string[]} */
  const paths = [];
  for (const value of [...doc.dirty, ...doc.open]) {
    if (typeof value !== "string") continue;
    const path = normalizePath(value);
    if (path && !paths.includes(path)) paths.push(path);
  }
  return paths;
}

/**
 * An explicit `level` wins; otherwise the IDE's panel choice applies; with
 * neither, `full` keeps the original behaviour.
 * @param {unknown} requested
 * @param {WorkingSetDoc} workingSet
 * @returns {RepoMapLevel}
 */
function resolveLevel(requested, workingSet) {
  if (typeof requested === "string") {
    // An explicit but unknown level must not silently inherit the IDE's choice.
    return REPO_MAP_LEVELS.has(requested) ? /** @type {RepoMapLevel} */ (requested) : "full";
  }
  if (
    typeof workingSet.level === "string" &&
    REPO_MAP_LEVELS.has(workingSet.level)
  ) {
    return /** @type {RepoMapLevel} */ (workingSet.level);
  }
  return "full";
}

/** @param {unknown} value @returns {string[]} */
function explicitPaths(value) {
  if (!Array.isArray(value)) return [];
  /** @type {string[]} */
  const paths = [];
  for (const entry of value) {
    if (typeof entry !== "string") continue;
    const path = normalizePath(entry);
    if (path && !paths.includes(path)) paths.push(path);
  }
  return paths;
}

/** @param {unknown} path @returns {string} */
function normalizePath(path) {
  return String(path)
    .replace(/\\/g, "/")
    .replace(/^\.\//, "")
    .replace(/\/+$/, "");
}

/** @param {number | undefined} depth @returns {string} */
function indent(depth) {
  return "  ".repeat(Math.max(0, Number(depth) || 0));
}

/** @param {SnapshotSymbol} symbol @returns {string} */
function symbolLine(symbol) {
  const signature = typeof symbol.signature === "string" ? symbol.signature : "";
  return `${indent(symbol.depth)}- ${symbol.kind} ${symbol.name}${signature} (line ${symbol.line})`;
}

/** @param {SnapshotSymbol} entry @returns {boolean} */
function folds(entry) {
  // Only variables fold: a struct's fields are its layout and must stay named.
  return entry.kind === "variable";
}

// Mirrors `repo_wiki::symbol_map::symbol_lines`: locals are hidden unless
// asked for, access levels become their own line, and runs of variables fold
// into one summary line so fields do not bury methods.
/**
 * @param {SnapshotSymbol[]} symbols
 * @param {boolean} [includeLocals]
 * @returns {string[]}
 */
function symbolLines(symbols, includeLocals) {
  const visible = (symbols || []).filter((symbol) => includeLocals || !symbol.local);
  /** @type {string[]} */
  const lines = [];
  /** @type {string | null} */
  let lastAccess = null;
  let index = 0;
  while (index < visible.length) {
    const symbol = visible[index];
    const accessKey =
      symbol.access == null
        ? null
        : `${symbol.owner || ""}\u0000${symbol.access}\u0000${symbol.depth || 0}`;
    if (symbol.access != null && accessKey !== lastAccess) {
      lines.push(`${indent((symbol.depth || 0) - 1)}- \`${symbol.access}:\``);
    }
    lastAccess = accessKey;

    let end = index + 1;
    if (folds(symbol)) {
      while (end < visible.length) {
        const next = visible[end];
        if (
          next.kind !== symbol.kind ||
          (next.owner || "") !== (symbol.owner || "") ||
          (next.access || "") !== (symbol.access || "") ||
          Boolean(next.local) !== Boolean(symbol.local)
        ) {
          break;
        }
        end += 1;
      }
    }
    if (end - index >= FOLD_THRESHOLD) {
      lines.push(
        `${indent(symbol.depth)}- ${symbol.kind} x${end - index} ` +
          `(lines ${symbol.line}\u2013${visible[end - 1].line})`,
      );
    } else {
      for (const entry of visible.slice(index, end)) lines.push(symbolLine(entry));
    }
    index = end;
  }
  return lines;
}

// Mirrors the cap in `SymbolMap::file_block`: the first visible definitions, then
// one line saying how many were left for the `symbols` tool.
/**
 * @param {SnapshotSymbol[]} symbols
 * @param {boolean} [includeLocals]
 * @returns {string[]}
 */
function cappedSymbolLines(symbols, includeLocals) {
  const visible = (symbols || []).filter((symbol) => includeLocals || !symbol.local);
  const kept = Math.min(visible.length, MAX_SYMBOLS_PER_FILE);
  const lines = symbolLines(visible.slice(0, kept), includeLocals);
  if (kept < visible.length) lines.push(`… +${visible.length - kept} more symbols`);
  return lines;
}

/** @param {SnapshotFile} file @returns {string} */
function fileHeader(file) {
  if (file.in == null && file.out == null && file.lines == null) {
    // Version 1 snapshots carry no counts; do not invent zeros.
    return `\`${file.path}\``;
  }
  // A snapshot written before `deps` existed simply omits it.
  const deps = file.deps == null ? "" : ` / deps ${file.deps}`;
  return (
    `\`${file.path}\` (in ${file.in || 0} / out ${file.out || 0}${deps}, ` +
    `${file.lines || 0} lines)`
  );
}

/** @param {number} requested @returns {number} */
function clampLimit(requested) {
  return Number.isFinite(requested) && requested >= 1
    ? Math.min(Math.floor(requested), MAX_FILE_LIMIT)
    : DEFAULT_FILE_LIMIT;
}

// Renders the file blocks of one page, best-ranked first, until the budget for
// the body runs out. Mirrors `render_ranked` in `repo_wiki::symbol_map`.
/**
 * @param {SnapshotFile[]} files
 * @param {number} start
 * @param {number} end
 * @param {number} budget
 * @param {RepoMapOptions} options
 * @returns {{body: string, written: number}}
 */
function renderPageBody(files, start, end, budget, options) {
  const body = [];
  let written = start;
  for (const file of files.slice(start, end)) {
    const lines = [fileHeader(file)];
    if (!options.filesOnly) lines.push(...cappedSymbolLines(file.symbols, options.includeLocals));
    const block = `\n${lines.join("\n")}\n`;
    if (block.length > budget && written > start) break;
    budget = Math.max(0, budget - block.length);
    body.push(block);
    written += 1;
  }
  return { body: body.join(""), written };
}

// Paths one page may list after its body, mirroring `omitted_path_limit` in
// `repo_wiki::symbol_map`.
/** @param {number} limit @returns {number} */
function omittedPathLimit(limit) {
  return limit <= 5 ? MAX_OMITTED_PATHS_SMALL : MAX_OMITTED_PATHS;
}

// Honest coverage for the whole build, mirroring `SymbolMap::coverage_notes`:
// how many candidates became map entries, why the rest did not, and what never
// became a candidate at all.
/**
 * @param {SnapshotStats} stats
 * @param {number} total
 * @returns {string[]}
 */
function coverageNotes(stats, total) {
  const notes = [];
  if (Number.isFinite(stats.considered) && stats.considered > 0) {
    const reasons = [];
    if (stats.unsupported > 0) reasons.push(`${stats.unsupported} unsupported language`);
    if (stats.too_large > 0) reasons.push(`${stats.too_large} over ${MAX_FILE_BYTES / 1024} KiB`);
    if (stats.over_budget > 0) reasons.push(`${stats.over_budget} over the byte budget`);
    if (stats.file_limit > 0) reasons.push(`${stats.file_limit} beyond the ${MAX_FILES}-file limit`);
    if (stats.unreadable > 0) reasons.push(`${stats.unreadable} unreadable`);
    const suffix = reasons.length === 0 ? "" : ` (${reasons.join(", ")})`;
    notes.push(
      `Parsed ${stats.parsed} / ${stats.considered} candidate files${suffix}; ${total} with definitions.`,
    );
  }
  if (stats.vendored_skipped > 0) {
    notes.push(`Excluded before scanning: ${stats.vendored_skipped} vendored or generated paths.`);
  }
  return notes;
}

// Everything before the body: the header, the ordering note and the coverage
// of the build the page was cut from. An offset at or past `total` leaves an
// empty page; saying so beats printing a range that runs backwards.
/**
 * @param {SnapshotDoc} doc
 * @param {number} written
 * @param {number} start
 * @param {number} end
 * @param {number} total
 * @param {RepoMapOptions} options
 * @returns {string}
 */
function renderPageHead(doc, written, start, end, total, options) {
  let header;
  if (start >= total) {
    header =
      `showing 0 of ${total} files (offset ${options.offset} is past the end; ` +
      `use an offset below ${total})`;
  } else {
    header = `showing ${start + 1}\u2013${written} of ${total} files with definitions`;
  }
  // Only the budget needs an explanation: a page cut by `limit` is the page the
  // caller asked for, and the paging hint below covers it.
  if (written < end) {
    header +=
      ` (output budget reached; use offset=${written} for the next page, or call ` +
      "symbols(path) for one file)";
  }
  const head = ["## Repository map", "", `${header}.`];
  head.push(typeof doc.order === "string" ? doc.order : DEFAULT_ORDER);

  const stats = doc.stats;
  if (stats && Number.isFinite(stats.considered) && Number.isFinite(stats.parsed)) {
    head.push(...coverageNotes(stats, total));
  }
  if (options.legacy) head.push(LEGACY_SNAPSHOT);
  return `${head.join("\n")}\n`;
}

// Everything after the body, with the widest "+N more omitted" line its count
// can produce, so the body budget never eats that room.
/**
 * @param {number} written
 * @param {number} start
 * @param {number} end
 * @param {number} total
 * @param {RepoMapOptions} options
 * @returns {string}
 */
function renderPageTailReserve(written, start, end, total, options) {
  let tail = "";
  const skipped = total - written;
  if (skipped > 0) {
    tail += `\nOmitted files (${skipped}, paths only):\n`;
    tail += `… +${skipped} more omitted (call files_only or raise offset to list them)\n`;
  }
  if (written > start && written === end) {
    tail += `\nNext page: offset=${written}, limit=${options.limit}.\n`;
  }
  if (options.includeLocals) tail += "\nIncludes local variables.\n";
  return tail;
}

/**
 * @param {SnapshotDoc} doc
 * @param {RepoMapOptions} options
 * @returns {string}
 */
function renderRepoMap(doc, options) {
  const files = doc.files;
  const total = files.length;
  const start = Math.min(Math.max(0, options.offset), total);
  const end = Math.min(start + options.limit, total);

  if (total === 0) {
    return "## Repository map\n\nNo definitions were found in this repository.";
  }

  // The whole page shares one budget: the body is measured against what the
  // framing and the omitted list leave behind. Each block starts with a blank
  // line, exactly like the IDE's renderer, so both surfaces produce the same
  // text for the same snapshot.
  const maxChars =
    typeof doc.max_chars === "number" && doc.max_chars > 0 ? doc.max_chars : FALLBACK_MAX_CHARS;
  let bodyBudget = maxChars;
  let attempts = 0;
  let head = "";
  let body = "";
  let written = start;
  let reserveLen = 0;
  for (;;) {
    const rendered = renderPageBody(files, start, end, bodyBudget, options);
    head = renderPageHead(doc, rendered.written, start, end, total, options);
    reserveLen = renderPageTailReserve(rendered.written, start, end, total, options).length;
    body = rendered.body;
    written = rendered.written;
    const used = head.length + body.length + reserveLen;
    // A page always keeps its first file, so a budget too small for the framing
    // alone cannot be satisfied and is left as best effort.
    if (used <= maxChars || written <= start + 1 || attempts >= 8) break;
    bodyBudget = Math.max(0, bodyBudget - Math.max(1, used - maxChars));
    attempts += 1;
  }

  let text = head + body;
  // The whole tail is reserved before any path is printed, so the list can only
  // use what the header, the body and the trailing notes leave.
  let room = Math.max(0, maxChars - (text.length + reserveLen));
  const skipped = total - written;
  if (skipped > 0) {
    text += `\nOmitted files (${skipped}, paths only):\n`;
    // Show whole paths while they fit, never more than the page's cap, and name
    // the rest in one line.
    let shown = 0;
    for (const file of files.slice(written, written + omittedPathLimit(options.limit))) {
      const line = `${file.path}\n`;
      if (line.length > room) break;
      room -= line.length;
      text += line;
      shown += 1;
    }
    if (shown < skipped) {
      text += `… +${skipped - shown} more omitted (call files_only or raise offset to list them)\n`;
    }
  }
  if (written > start && written === end) {
    text += `\nNext page: offset=${written}, limit=${options.limit}.\n`;
  }
  if (options.includeLocals) text += "\nIncludes local variables.\n";
  return text;
}

/** @param {SnapshotDoc} doc @param {unknown} requested @returns {SnapshotFile | string | undefined} */
function findFile(doc, requested) {
  const wanted = normalizePath(requested);
  if (!wanted) return undefined;
  // The agent may pass a project-relative path or the absolute one it saw in
  // its working directory; accept both without guessing further.
  return (
    doc.files.find((file) => file.path === wanted) ||
    doc.files.find((file) => file.path.endsWith(`/${wanted}`)) ||
    doc.files.find((file) => wanted.endsWith(`/${file.path}`)) ||
    (Array.isArray(doc.empty_files)
      ? doc.empty_files.find((path) => path === wanted)
      : undefined)
  );
}

/** @param {string} path @returns {boolean} */
function isSourcePath(path) {
  const name = String(path).toLowerCase();
  const dot = name.lastIndexOf(".");
  return dot >= 0 && SOURCE_EXTENSIONS.has(name.slice(dot));
}

// Same rule as `is_vendored_path` in `repo_wiki::symbol_map`: a hidden or
// known vendored directory anywhere before the file name.
/** @param {string} path @returns {boolean} */
function isVendoredPath(path) {
  const parts = normalizePath(path).split("/");
  return parts
    .slice(0, -1)
    .some((part) => part.startsWith(".") || VENDORED_DIRS.has(part));
}

/**
 * @param {SnapshotDoc} doc
 * @param {unknown} requested
 * @param {SymbolOptions} options
 * @returns {string}
 */
function renderSymbols(doc, requested, options) {
  if (typeof requested !== "string" || requested.trim() === "") {
    return "Pass the file path, relative to the project root.";
  }
  const wanted = normalizePath(requested);
  const file = findFile(doc, requested);
  if (!file) {
    if (isVendoredPath(wanted)) {
      return (
        `\`${wanted}\` is inside a vendored or generated directory, which the repository map ` +
        "deliberately skips (for example `node_modules`, `dist`, `target`, or `vendor`), so it " +
        "has no symbols."
      );
    }
    if (!isSourcePath(wanted)) {
      return (
        `\`${wanted}\` is not a source file the repository map indexes, so it has no symbols. ` +
        "Only source files with a supported grammar are parsed; documents, data files and " +
        "generated files are not."
      );
    }
    let onDisk = false;
    try {
      onDisk = existsSync(wanted);
    } catch {
      onDisk = false;
    }
    if (!onDisk) {
      return (
        `\`${wanted}\` is not on disk in this project. Check the path (it is relative to the ` +
        "project root) and call again."
      );
    }
    const budget =
      doc.stats && (Number(doc.stats.over_budget) > 0 || Number(doc.stats.file_limit) > 0);
    return (
      `\`${wanted}\` exists on disk but is not in the repository map snapshot. ` +
      (budget
        ? "The build skipped it because the scan reached its output budget, which covers the " +
          "byte budget and the file limit. Ask the user to rebuild the Repository Map with a " +
          "larger budget, or call `repo_map` with `files_only` to list the files it did index."
        : "It may be new, ignored by `.gitignore`, or unreadable. Ask the user to open the " +
          "Repository Map panel in Wu to rebuild the snapshot, or call `repo_map` with " +
          "`files_only` to list the files it did index.")
    );
  }
  const path = typeof file === "string" ? file : file.path;
  if (typeof file === "string" || !file.symbols || file.symbols.length === 0) {
    return (
      `\`${path}\` is a source file the map parsed, but it defines nothing ` +
      "(only statements, declarations it does not own, or comments)."
    );
  }

  const head = [fileHeader(file)];
  if (options.legacy) head.push(LEGACY_SNAPSHOT);
  head.push("");
  const lines = symbolLines(file.symbols, options.includeLocals);
  if (lines.length === 0) {
    head.push(
      "Only local variables were found; call again with include_locals=true to list them.",
    );
  } else {
    head.push(...lines);
  }
  return head.join("\n");
}

const TRUNCATED_DIAGNOSTICS =
  "The snapshot was capped when the IDE wrote it, so older diagnostics are missing from this list.";

// A snapshot older than this is called out instead of quietly reported, so an
// agent can tell a fresh list from one that predates the user's last edit.
const DIAGNOSTICS_STALE_AFTER_SECONDS = 5 * 60;

/** @param {number} count @param {string} noun @returns {string} */
function plural(count, noun) {
  return `${count} ${noun}${count === 1 ? "" : "s"}`;
}

/** @param {unknown} generatedAt @param {number} now @returns {number | null} */
function snapshotAgeSeconds(generatedAt, now) {
  if (typeof generatedAt !== "string") return null;
  const written = Date.parse(generatedAt);
  if (!Number.isFinite(written)) return null;
  return Math.max(0, Math.round((now - written) / 1000));
}

/**
 * @param {DiagnosticsDoc} doc
 * @param {number} now
 * @returns {boolean}
 */
function isStaleDiagnostics(doc, now) {
  const age = snapshotAgeSeconds(doc.generated_at, now);
  return age !== null && age >= DIAGNOSTICS_STALE_AFTER_SECONDS;
}

/** @param {number} seconds @returns {string} */
function formatAge(seconds) {
  if (seconds < 90) return `${seconds}s`;
  if (seconds < 90 * 60) return `${Math.round(seconds / 60)}m`;
  if (seconds < 48 * 60 * 60) return `${Math.round(seconds / 3600)}h`;
  return `${Math.round(seconds / (24 * 60 * 60))}d`;
}

// The first line of the tool output: how old the snapshot is, so the list below
// is never mistaken for live state, plus what it covers.
/**
 * @param {DiagnosticsDoc} doc
 * @param {DiagnosticItem[]} matched
 * @param {number} fileCount
 * @param {number} now
 * @returns {string | null}
 */
function freshnessLine(doc, matched, fileCount, now) {
  const age = snapshotAgeSeconds(doc.generated_at, now);
  if (age === null) return null;
  const size = `${plural(matched.length, "diagnostic")} in ${plural(fileCount, "file")}`;
  if (age >= DIAGNOSTICS_STALE_AFTER_SECONDS) {
    return `Snapshot is ${formatAge(age)} old; ask the user to refresh the Problems panel · ${size}`;
  }
  return `Snapshot written ${formatAge(age)} ago · ${size}`;
}

// A repository map is only rebuilt when the user opens or refreshes the panel,
// so it ages on its own while the working tree moves on. An agent that cannot
// see the age reads line numbers from a file that has since grown (#17).
const REPO_MAP_STALE_AFTER_SECONDS = 30 * 60;

/**
 * The line that goes above the map and above one file's symbols.
 * @param {SnapshotDoc} doc
 * @param {number} now
 * @returns {string | null}
 */
function repoMapFreshnessLine(doc, now) {
  const age = snapshotAgeSeconds(doc.generated_at, now);
  if (age === null) return null;
  if (age >= REPO_MAP_STALE_AFTER_SECONDS) {
    return (
      `Map written ${formatAge(age)} ago; the line numbers may be out of date, so ask the user to ` +
      "refresh the Repository Map panel before relying on them."
    );
  }
  return `Map written ${formatAge(age)} ago.`;
}

/** @param {number} requested @returns {number} */
function clampDiagnosticsLimit(requested) {
  return Number.isFinite(requested) && requested >= 1
    ? Math.min(Math.floor(requested), MAX_DIAGNOSTICS_LIMIT)
    : DEFAULT_DIAGNOSTICS_LIMIT;
}

/** @param {DiagnosticItem} item @param {string} wanted @returns {boolean} */
function matchesPath(item, wanted) {
  return (
    !wanted ||
    item.path === wanted ||
    item.path.endsWith(`/${wanted}`) ||
    wanted.endsWith(`/${item.path}`)
  );
}

// One line per diagnostic, grouped under the file it belongs to, so an agent
// can read the list and open the exact position.
/**
 * @param {DiagnosticsDoc} doc
 * @param {DiagnosticsOptions} options
 * @returns {string}
 */
function renderDiagnostics(doc, options) {
  const wanted = options.path ? normalizePath(options.path) : "";
  const matched = (doc.items || []).filter(
    (item) =>
      (!options.severity || item.severity === options.severity) &&
      matchesPath(item, wanted),
  );
  const counts = { error: 0, warning: 0, info: 0 };
  for (const item of matched) {
    if (item.severity in counts) counts[item.severity] += 1;
  }
  const fileCount = new Set(matched.map((item) => item.path)).size;

  const head = ["## Diagnostics", ""];
  const freshness = freshnessLine(doc, matched, fileCount, Date.now());
  if (freshness) head.push(freshness);
  if (matched.length === 0) {
    const scope =
      (options.severity ? ` with severity \`${options.severity}\`` : "") +
      (wanted ? ` in \`${wanted}\`` : "");
    head.push(`No diagnostics${scope}.`);
    if (doc.truncated) head.push(TRUNCATED_DIAGNOSTICS);
    return head.join("\n");
  }

  const shown = matched
    .slice()
    .sort(
      (left, right) =>
        String(left.path).localeCompare(String(right.path)) ||
        Number(left.line) - Number(right.line) ||
        Number(left.column) - Number(right.column),
    )
    .slice(0, options.limit);

  const showing =
    shown.length === matched.length
      ? `showing all ${matched.length}`
      : `showing ${shown.length} of ${matched.length}`;
  head.push(
    `${plural(counts.error, "error")}, ${plural(counts.warning, "warning")}, ` +
      `${counts.info} info, ${showing}.`,
  );
  if (doc.truncated) head.push(TRUNCATED_DIAGNOSTICS);

  const body = [];
  let currentPath = null;
  for (const item of shown) {
    if (item.path !== currentPath) {
      currentPath = item.path;
      body.push("", `\`${item.path}\``);
    }
    const code = item.code ? ` (${item.code})` : "";
    const message = String(item.message).replace(/\s+/g, " ").trim();
    body.push(`- ${item.path}:${item.line}:${item.column} ${item.severity}${code} ${message}`);
  }

  let text = `${head.join("\n")}\n${body.join("\n")}`;
  if (matched.length > shown.length) {
    text +=
      `\n\nShowing ${shown.length} of ${matched.length}. Raise \`limit\` ` +
      `(max ${MAX_DIAGNOSTICS_LIMIT}), or filter by \`path\` or \`severity\`.`;
  }
  return `${text}\n`;
}

/**
 * The whole snapshot, including files that parsed but define nothing. Rust's
 * `SymbolMap::files` holds both; the v2 snapshot splits them into `files` and
 * `empty_files`, so both renderers have to put them back together.
 * @param {SnapshotDoc} doc
 * @returns {SnapshotFile[]}
 */
function docEntries(doc) {
  return [
    ...doc.files,
    ...(Array.isArray(doc.empty_files)
      ? doc.empty_files.map((path) => ({ path, symbols: [] }))
      : []),
  ];
}

/**
 * Mirrors `digest_symbols`: top-level kinds first, then members, never locals.
 * @param {SnapshotSymbol[]} symbols
 * @param {number} limit
 * @returns {SnapshotSymbol[]}
 */
function representativeSymbols(symbols, limit) {
  const topLevel = new Set([
    "function",
    "class",
    "struct",
    "enum",
    "macro",
    "constant",
    "trait",
    "interface",
    "module",
    "type",
  ]);
  return symbols
    .filter((symbol) => !symbol.local)
    .sort((left, right) => Number(topLevel.has(right.kind)) - Number(topLevel.has(left.kind)))
    .slice(0, limit);
}

/** @typedef {{children: Record<string, OutlineDir>, files: SnapshotFile[]}} OutlineDir */

/**
 * The outline's rows as `[line, isFile]`, so the renderer can count only the
 * files it printed and leave the directory headers out of the omitted total.
 * @param {SnapshotDoc} doc
 * @returns {Array<[string, boolean]>}
 */
function outlineRows(doc) {
  /** @type {OutlineDir} */
  const root = { children: {}, files: [] };
  for (const file of docEntries(doc)) {
    const parts = file.path.split("/");
    parts.pop();
    let node = root;
    for (const part of parts) {
      if (!node.children[part]) node.children[part] = { children: {}, files: [] };
      node = node.children[part];
    }
    node.files.push(file);
  }

  /** @type {Array<[string, boolean]>} */
  const rows = [];
  /**
   * @param {OutlineDir} node
   * @param {number} depth
   */
  const walk = (node, depth) => {
    const indent = "  ".repeat(depth);
    for (const name of Object.keys(node.children).sort()) {
      rows.push([`${indent}${name}/\n`, false]);
      walk(node.children[name], depth + 1);
    }
    for (const file of node.files) {
      const name = file.path.split("/").pop() || file.path;
      let line = `${indent}${name}`;
      const representatives = representativeSymbols(file.symbols || [], OUTLINE_SYMBOLS_PER_FILE);
      if (representatives.length === 0) {
        line += " — parsed, but defines nothing";
      } else {
        line += ` — ${representatives.map((symbol) => `${symbol.kind} ${symbol.name} (${symbol.line})`).join("、")}`;
      }
      const depPaths = Array.isArray(file.dep_paths) ? [...file.dep_paths].sort() : [];
      if (depPaths.length > 0) {
        const extra = Math.max(0, depPaths.length - OUTLINE_SYMBOLS_PER_FILE);
        line += ` → ${depPaths.slice(0, OUTLINE_SYMBOLS_PER_FILE).join(", ")}`;
        if (extra > 0) line += ` (+${extra} more)`;
      }
      rows.push([`${line}\n`, true]);
    }
  };
  walk(root, 0);
  return rows;
}

/**
 * L0: a directory tree with three representative definitions per file and the
 * resolved dependency edges. Mirrors `SymbolMap::to_outline`.
 * @param {SnapshotDoc} doc
 * @param {RepoMapOptions} options
 * @returns {string}
 */
function renderOutline(doc, options) {
  const entries = docEntries(doc);
  const edges = entries.reduce((total, file) => total + (file.dep_paths || []).length, 0);
  const header =
    `## Outline\n\n${entries.length} files, ${edges} dependency edges ` +
    `(budget ${MAX_OUTLINE_CHARS} chars).\n`;
  const legacyNote = options.legacy ? `${LEGACY_SNAPSHOT}\n` : "";
  const reserve = `… +${entries.length} more files\n`.length + legacyNote.length;
  const budget = Math.max(0, MAX_OUTLINE_CHARS - header.length - reserve);
  let text = header;
  let written = 0;
  let used = 0;
  for (const [line, isFile] of outlineRows(doc)) {
    const cost = line.length;
    if (used + cost > budget && written > 0) break;
    used += cost;
    text += line;
    if (isFile) written += 1;
  }
  const remaining = entries.length - written;
  if (remaining > 0) text += `… +${remaining} more files\n`;
  return text + legacyNote;
}

/**
 * One file of the working set; `symbols` is uncapped except for the shared
 * 40-definition cap, which names the `symbols` tool for the rest.
 * @param {SnapshotFile} file
 * @param {boolean} dependency
 * @returns {string}
 */
function workingSetFileBlock(file, dependency) {
  let block = `\n\`${file.path}\``;
  if (dependency) block += " (dependency)";
  if (!file.symbols || file.symbols.length === 0) {
    return `${block} — parsed, but defines nothing\n`;
  }
  block += "\n";
  const visible = file.symbols.filter((symbol) => !symbol.local);
  const kept = Math.min(visible.length, MAX_SYMBOLS_PER_FILE);
  for (const line of symbolLines(visible.slice(0, kept), true)) block += `${line}\n`;
  if (kept < visible.length) {
    block += `… +${visible.length - kept} more symbols (call \`symbols\` for this file)\n`;
  }
  return block;
}

/**
 * Diagnostics restricted to the working-set paths. The diagnostics tool has
 * its own refresh protocol; here a stale or missing snapshot is named so an
 * agent does not mistake old errors for the current state.
 * @param {DiagnosticsDoc | undefined} doc
 * @param {string[]} paths
 * @returns {string}
 */
function workingSetDiagnostics(doc, paths) {
  if (!doc) return "Diagnostics: no diagnostics snapshot available.\n";
  const items = Array.isArray(doc.items) ? doc.items : [];
  const matched = items.filter((item) => paths.some((path) => matchesPath(item, path)));
  const head = ["Diagnostics:"];
  if (isStaleDiagnostics(doc, Date.now())) {
    head.push("The snapshot is old; refresh the Problems panel in Wu before relying on it.");
  }
  if (matched.length === 0) {
    return `${head.join("\n")}\nNo diagnostics in these files.\n`;
  }
  const shown = matched
    .slice()
    .sort(
      (left, right) =>
        String(left.path).localeCompare(String(right.path)) ||
        Number(left.line) - Number(right.line) ||
        Number(left.column) - Number(right.column),
    )
    .slice(0, MAX_WORKING_SET_DIAGNOSTICS);
  head.push(
    `showing ${shown.length} of ${matched.length}` +
      (doc.truncated ? " (the snapshot was capped when Wu wrote it)" : ""),
  );
  const lines = shown.map((item) => {
    const code = item.code ? ` (${item.code})` : "";
    const message = String(item.message).replace(/\s+/g, " ").trim();
    return `- ${item.path}:${item.line}:${item.column} ${item.severity}${code} ${message}`;
  });
  return `${head.join("\n")}\n${lines.join("\n")}\n`;
}

/**
 * L1: full symbols for the requested files, the definitions of their resolved
 * import targets, and diagnostics in those files. Mirrors
 * `SymbolMap::to_working_set`; only the diagnostics section is server-side.
 * @param {SnapshotDoc} doc
 * @param {RepoMapOptions} options
 * @param {string[]} paths
 * @param {DiagnosticsDoc | undefined} diagnosticsDoc
 * @returns {string}
 */
function renderWorkingSet(doc, options, paths, diagnosticsDoc) {
  const entries = docEntries(doc);
  /** @type {SnapshotFile[]} */
  const chosen = [];
  /** @type {string[]} */
  const missing = [];
  const normalizedPaths = paths.map(normalizePath).filter((path) => path.length > 0);
  for (const path of normalizedPaths) {
    const entry = entries.find(
      (candidate) => candidate.path === path || candidate.path.endsWith(`/${path}`),
    );
    if (entry) {
      if (!chosen.includes(entry)) chosen.push(entry);
    } else if (!missing.includes(path)) {
      missing.push(path);
    }
  }
  const explicit = chosen.length;
  const targets = chosen.slice(0, explicit).flatMap((file) => file.dep_paths || []);
  for (const target of targets) {
    if (chosen.some((file) => file.path === target)) continue;
    const entry = entries.find((candidate) => candidate.path === target);
    if (entry) chosen.push(entry);
  }
  const dependencies = chosen.length - explicit;
  const diagnostics = workingSetDiagnostics(diagnosticsDoc, [
    ...normalizedPaths,
    ...chosen.slice(explicit).map((file) => file.path),
  ]);
  const header =
    `## Working set\n\n${explicit} files requested, ${dependencies} dependency files ` +
    `included, ${missing.length} not in the map (budget ${MAX_WORKING_SET_CHARS} chars).\n`;
  const reserve =
    `… +${chosen.length + missing.length} more files\n`.length + diagnostics.length;
  const budget = Math.max(0, MAX_WORKING_SET_CHARS - header.length - reserve);
  let text = header;
  let written = 0;
  let used = 0;
  for (let index = 0; index < chosen.length; index += 1) {
    const block = workingSetFileBlock(chosen[index], index >= explicit);
    const cost = block.length;
    if (used + cost > budget && written > 0) break;
    used += cost;
    text += block;
    written += 1;
  }
  for (const path of missing) {
    const line = `\n\`${path}\` is not in the repository map; call \`symbols\` for it.\n`;
    const cost = line.length;
    if (used + cost > budget && written > 0) break;
    used += cost;
    text += line;
    written += 1;
  }
  const remaining = chosen.length + missing.length - written;
  if (remaining > 0) text += `… +${remaining} more files\n`;
  return text + diagnostics;
}

/** @param {string} line @returns {string} */
function clipSearchLine(line) {
  const trimmed = line.trim();
  return trimmed.length > MAX_SEARCH_LINE_CHARS
    ? `${trimmed.slice(0, MAX_SEARCH_LINE_CHARS)}…`
    : trimmed;
}

// The walk never consults git: the files an agent is editing are usually the
// untracked ones, which `git grep` cannot see.
/**
 * @param {string} projectRoot
 * @param {string} searchRoot
 * @param {string} query
 * @param {number} limit
 * @returns {SearchOutcome}
 */
function searchWorkingTree(projectRoot, searchRoot, query, limit) {
  /** @type {SearchMatch[]} */
  const matches = [];
  let filesScanned = 0;
  let filesCapped = false;
  /** @type {string[]} */
  const directories = [searchRoot];
  while (directories.length > 0 && matches.length < limit) {
    if (filesScanned >= MAX_SEARCH_FILES) {
      filesCapped = true;
      break;
    }
    const directory = directories.pop();
    if (directory === undefined) break;
    /** @type {import("node:fs").Dirent[]} */
    let entries;
    try {
      entries = readdirSync(directory, { withFileTypes: true });
    } catch {
      continue;
    }
    entries.sort((left, right) => left.name.localeCompare(right.name));
    for (let index = entries.length - 1; index >= 0; index -= 1) {
      const entry = entries[index];
      if (entry === undefined) continue;
      if (entry.isDirectory()) {
        // Hidden and vendored directories hold dependencies and caches, not
        // the working tree the agent is editing.
        if (entry.name.startsWith(".") || VENDORED_DIRS.has(entry.name)) continue;
        directories.push(join(directory, entry.name));
        continue;
      }
      // Symlinks are skipped so the walk cannot leave the project or loop.
      if (!entry.isFile()) continue;
      if (filesScanned >= MAX_SEARCH_FILES) {
        filesCapped = true;
        break;
      }
      const absolutePath = join(directory, entry.name);
      const projectPath = normalizePath(relative(projectRoot, absolutePath));
      filesScanned += 1;
      if (entry.name.includes(query)) {
        matches.push({ path: projectPath, line: 0, text: "" });
        if (matches.length >= limit) break;
      }
      /** @type {string} */
      let content;
      try {
        if (statSync(absolutePath).size > MAX_FILE_BYTES) continue;
        content = readFileSync(absolutePath, "utf8");
      } catch {
        continue;
      }
      // Most files do not contain the query. Avoid allocating a line array
      // for them before checking whether a match is even possible.
      if (content.includes("\0") || !content.includes(query)) continue;
      for (const [lineIndex, line] of content.split(/\r?\n/).entries()) {
        if (!line.includes(query)) continue;
        matches.push({ path: projectPath, line: lineIndex + 1, text: clipSearchLine(line) });
        if (matches.length >= limit) break;
      }
    }
  }
  return {
    matches,
    filesScanned,
    filesCapped,
    resultsCapped: matches.length >= limit,
  };
}

/** @param {string} root @param {string} candidate @returns {boolean} */
function isWithinProject(root, candidate) {
  const scoped = relative(root, candidate);
  return scoped !== ".." && !scoped.startsWith(`..${sep}`) && !isAbsolute(scoped);
}

/**
 * @param {string} projectRoot
 * @param {unknown} requested
 * @returns {{root: string} | {error: string}}
 */
function searchRoot(projectRoot, requested) {
  if (requested === undefined || requested === null || requested === "") {
    return { root: projectRoot };
  }
  if (typeof requested !== "string") {
    return { error: "Pass `path` as a project-relative directory." };
  }
  const wanted = normalizePath(requested);
  const candidate = resolve(projectRoot, wanted);
  if (!isWithinProject(projectRoot, candidate)) {
    return { error: "`path` must be inside the project root." };
  }
  try {
    // Explicitly scoped paths may contain a symlink/junction. Check the actual
    // destination before opening a directory outside the project's tree.
    const actual = realpathSync(candidate);
    if (!isWithinProject(projectRoot, actual)) {
      return { error: "`path` must be inside the project root." };
    }
    if (!statSync(actual).isDirectory()) return { error: `\`${wanted}\` is not a directory.` };
    return { root: actual };
  } catch {
    return { error: `\`${wanted}\` does not exist in the project.` };
  }
}

/** @param {unknown} requested @returns {number} */
function clampSearchLimit(requested) {
  const number = Number(requested);
  return Number.isFinite(number) && number >= 1
    ? Math.min(Math.floor(number), MAX_SEARCH_LIMIT)
    : DEFAULT_SEARCH_LIMIT;
}

/**
 * @param {SearchOutcome} outcome
 * @param {SearchOptions} options
 * @returns {string}
 */
function renderSearch(outcome, options) {
  const matchNoun = outcome.matches.length === 1 ? "match" : "matches";
  const head = ["## Search", ""];
  if (outcome.matches.length === 0) {
    head.push(
      `No matches for \`${options.query}\` in ${plural(outcome.filesScanned, "file")} searched.`,
    );
  } else {
    head.push(
      `${outcome.matches.length} ${matchNoun} for \`${options.query}\` in ` +
        `${plural(outcome.filesScanned, "file")} scanned.`,
    );
  }
  if (outcome.filesCapped) {
    head.push(
      `Stopped after scanning ${MAX_SEARCH_FILES} files; narrow \`path\` to search the rest.`,
    );
  }
  if (outcome.resultsCapped) {
    head.push(
      `Showing the first ${outcome.matches.length}; raise \`limit\` (max ${MAX_SEARCH_LIMIT}) ` +
        "or narrow `path` for more.",
    );
  }
  /** @type {string[]} */
  const lines = [];
  /** @type {string | null} */
  let currentPath = null;
  for (const match of outcome.matches) {
    if (match.path !== currentPath) {
      currentPath = match.path;
      lines.push("", `\`${match.path}\``);
    }
    lines.push(match.line === 0 ? "- file name" : `- line ${match.line}: ${match.text}`);
  }
  if (lines.length === 0) return `${head.join("\n")}\n`;
  return `${head.join("\n")}\n${lines.join("\n")}\n`;
}

const TOOLS = [
  {
    name: "repo_map",
    description:
      "The project's repository map. `level` picks a context size: `outline` (directory tree, " +
      "three representative symbols per file and resolved dependency edges, about 500 tokens), " +
      "`working_set` (full symbols for the given files, their resolved import targets and the " +
      "diagnostics in them, about 2k tokens), or `full` (the default paged map). With no " +
      "`level`, the panel's choice is used; with no `paths`, the IDE's open and dirty files are. " +
      "Use `offset` to page the full map and `files_only` to list paths and line counts.",
    inputSchema: {
      type: "object",
      properties: {
        level: {
          type: "string",
          enum: ["outline", "working_set", "full"],
          description:
            "Which context view to render (default: the level chosen in Wu's Repository Map " +
            "panel, or full). `outline` and `working_set` ignore paging.",
        },
        paths: {
          type: "array",
          items: { type: "string" },
          description:
            "Project-relative files for `working_set` (default: the IDE's open and dirty files).",
        },
        limit: {
          type: "integer",
          minimum: 1,
          maximum: MAX_FILE_LIMIT,
          description:
            `How many files to include at most (default ${DEFAULT_FILE_LIMIT}). The page can ` +
            "end earlier when the output budget runs out; the header says so and `offset` " +
            "pages on.",
        },
        offset: {
          type: "integer",
          minimum: 0,
          description: "How many ranked files to skip, for paging (default 0).",
        },
        files_only: {
          type: "boolean",
          description: "List files with their line counts and reference counts, without symbols.",
        },
        include_locals: {
          type: "boolean",
          description:
            "Also list variables declared inside function bodies (default false).",
        },
      },
      additionalProperties: false,
    },
  },
  {
    name: "symbols",
    description: "Every definition the IDE found in one file of this project.",
    inputSchema: {
      type: "object",
      properties: {
        path: {
          type: "string",
          description: "File path relative to the project root, as shown by repo_map.",
        },
        include_locals: {
          type: "boolean",
          description:
            "Also list variables declared inside function bodies (default false).",
        },
      },
      required: ["path"],
      additionalProperties: false,
    },
  },
  {
    name: "diagnostics",
    description:
      "The language-server diagnostics Wu currently holds for this project: compile errors, " +
      "warnings and info, each with its file, line, column, code and message. Use it to find " +
      "out what is broken instead of asking the user to paste errors. Filter by `path` or " +
      "`severity`, and page with `limit`. If the snapshot is stale, calling this tool asks Wu " +
      "to refresh it; call again in a moment to read the fresh list.",
    inputSchema: {
      type: "object",
      properties: {
        path: {
          type: "string",
          description: "Only diagnostics in this file; project-relative or absolute.",
        },
        severity: {
          type: "string",
          enum: ["error", "warning", "info"],
          description: "Only diagnostics with this severity.",
        },
        limit: {
          type: "integer",
          minimum: 1,
          maximum: MAX_DIAGNOSTICS_LIMIT,
          description: `How many diagnostics to list (default ${DEFAULT_DIAGNOSTICS_LIMIT}).`,
        },
      },
      additionalProperties: false,
    },
  },
  {
    name: "search",
    description:
      "Literal substring search through this project's working tree, including files that are " +
      "not tracked by git. Matches file names and text lines, and returns project-relative paths " +
      "with one-based line numbers. Hidden and vendored directories, binary files and files over " +
      "1 MiB are skipped. This is a substring search, not a regex engine; narrow `path` or raise " +
      "`limit` when the result is cut short.",
    inputSchema: {
      type: "object",
      properties: {
        query: {
          type: "string",
          minLength: 1,
          description: "The exact, case-sensitive substring to look for.",
        },
        path: {
          type: "string",
          description:
            "Only search this directory, relative to the project root (default: the whole project).",
        },
        limit: {
          type: "integer",
          minimum: 1,
          maximum: MAX_SEARCH_LIMIT,
          description: `How many matches to return (default ${DEFAULT_SEARCH_LIMIT}).`,
        },
      },
      required: ["query"],
      additionalProperties: false,
    },
  },
];

/** @param {string} text @returns {TextResult} */
function textResult(text) {
  return { content: [{ type: "text", text }] };
}

/** @param {unknown} value @param {number} fallback @returns {number} */
function intOption(value, fallback) {
  const number = Number(value);
  return Number.isFinite(number) && number >= 0 ? Math.floor(number) : fallback;
}

/**
 * @param {unknown} name
 * @param {Record<string, unknown>} args
 * @returns {TextResult | undefined}
 */
function callTool(name, args) {
  if (name === "search") {
    const query = args.query;
    if (typeof query !== "string" || query.trim() === "") {
      return textResult("Pass a non-empty `query` to search for.");
    }
    const projectRoot = realpathSync(process.cwd());
    const scoped = searchRoot(projectRoot, args.path);
    if ("error" in scoped) return textResult(scoped.error);
    const limit = clampSearchLimit(args.limit);
    const outcome = searchWorkingTree(projectRoot, scoped.root, query, limit);
    return textResult(
      renderSearch(outcome, {
        query,
        path: typeof args.path === "string" ? args.path : "",
        limit,
      }),
    );
  }
  if (name === "diagnostics") {
    const loaded = loadDiagnosticsSnapshot();
    if ("error" in loaded) return textResult(loaded.error);
    const { doc } = loaded;
    if (isStaleDiagnostics(doc, Date.now())) {
      return textResult(
        requestDiagnosticsRefresh()
          ? DIAGNOSTICS_REFRESH_REQUESTED
          : STALE_DIAGNOSTICS_SNAPSHOT,
      );
    }
    const severity =
      typeof args.severity === "string" && DIAGNOSTIC_SEVERITIES.has(args.severity)
        ? /** @type {Severity} */ (args.severity)
        : undefined;
    return textResult(
      renderDiagnostics(doc, {
        path: typeof args.path === "string" ? args.path : "",
        severity,
        limit: clampDiagnosticsLimit(Number(args.limit)),
      }),
    );
  }
  if (name !== "repo_map" && name !== "symbols") {
    return undefined;
  }
  const loaded = loadSnapshot();
  if ("error" in loaded) return textResult(loaded.error);
  const { doc, legacy } = loaded;

  const includeLocals = Boolean(args && args.include_locals);
  // The age goes above the page, not inside it: the page text is rendered
  // byte-for-byte by the IDE too (`repo_wiki::symbol_map`), and that renderer
  // has no timestamp to print.
  const freshness = repoMapFreshnessLine(doc, Date.now());
  /** @param {string} page @returns {string} */
  const withFreshness = (page) => (freshness ? `${freshness}\n\n${page}` : page);
  if (name === "repo_map") {
    const workingSet = loadWorkingSet();
    const level = resolveLevel(args && args.level, workingSet);
    const options = {
      limit: clampLimit(Number(args && args.limit)),
      offset: intOption(args && args.offset, 0),
      filesOnly: Boolean(args && args.files_only),
      includeLocals,
      legacy: Boolean(legacy),
    };
    if (level === "outline") {
      return textResult(withFreshness(renderOutline(doc, options)));
    }
    if (level === "working_set") {
      const diagnosticsLoaded = loadDiagnosticsSnapshot();
      const diagnosticsDoc = "error" in diagnosticsLoaded ? undefined : diagnosticsLoaded.doc;
      const paths = explicitPaths(args && args.paths);
      return textResult(
        withFreshness(
          renderWorkingSet(
            doc,
            options,
            paths.length > 0 ? paths : workingSetPaths(workingSet),
            diagnosticsDoc,
          ),
        ),
      );
    }
    return textResult(withFreshness(renderRepoMap(doc, options)));
  }
  return textResult(
    withFreshness(
      renderSymbols(doc, args && args.path, {
        includeLocals,
        legacy: Boolean(legacy),
      }),
    ),
  );
}

/** @param {object} message */
function send(message) {
  process.stdout.write(`${JSON.stringify(message)}\n`);
}

/** @param {RpcRequest} message */
function handle(message) {
  const method = message.method || "";
  if (message.id === undefined) return; // notification

  /** @param {object} result */
  const reply = (result) => send({ jsonrpc: "2.0", id: message.id, result });
  /** @param {number} code @param {string} text */
  const fail = (code, text) =>
    send({ jsonrpc: "2.0", id: message.id, error: { code, message: text } });

  switch (method) {
    case "initialize":
      reply({
        protocolVersion: (message.params && message.params.protocolVersion) || "2025-06-18",
        capabilities: { tools: {} },
        serverInfo: { name: "wu-repo-map", version: "1.3.0" },
      });
      return;
    case "ping":
      reply({});
      return;
    case "tools/list":
      reply({ tools: TOOLS });
      return;
    case "tools/call": {
      const name = message.params && message.params.name;
      const result = callTool(name, (message.params && message.params.arguments) || {});
      if (!result) {
        fail(-32602, `unknown tool: ${name}`);
        return;
      }
      reply(result);
      return;
    }
    default:
      fail(-32601, `method not supported: ${method}`);
  }
}

// Pi starts this file directly; the guard keeps `require` from a test from
// taking over its stdin.
if (require.main === module) {
  const input = createInterface({ input: process.stdin, crlfDelay: Infinity });
  input.on("line", (line) => {
    const trimmed = line.trim();
    if (!trimmed) return;
    let message;
    try {
      message = JSON.parse(trimmed);
    } catch {
      return;
    }
    handle(message);
  });
}

module.exports = {
  DEFAULT_ORDER,
  SNAPSHOT_VERSION,
  callTool,
  diagnosticsRefreshPath,
  loadWorkingSet,
  renderDiagnostics,
  renderOutline,
  renderRepoMap,
  renderSearch,
  renderSymbols,
  renderWorkingSet,
  searchWorkingTree,
  omittedPathLimit,
  coverageNotes,
  repoMapFreshnessLine,
  resolveLevel,
  snapshotPath,
  workingSetPath,
};
