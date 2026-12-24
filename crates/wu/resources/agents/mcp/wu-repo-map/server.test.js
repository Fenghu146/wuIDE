// Run with `node --test server.test.js` from this directory. Cargo does not run
// these, but they pin the messages an agent sees when `symbols` cannot answer.
//
// `@ts-check` makes `tsc` read the annotations below; `script/check-mcp-types`
// runs it. The one that earns its keep is the `SnapshotDocV2` annotation on the
// shared fixture: it is what turns a field renamed in either language into a
// type error.
// @ts-check
"use strict";

const assert = require("node:assert/strict");
const {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} = require("node:fs");
const { tmpdir } = require("node:os");
const { dirname, join } = require("node:path");
const { after, test } = require("node:test");

const {
  DEFAULT_ORDER,
  SNAPSHOT_VERSION,
  callTool,
  diagnosticsRefreshPath,
  loadWorkingSet,
  omittedPathLimit,
  renderDiagnostics,
  renderOutline,
  renderRepoMap,
  renderSymbols,
  renderWorkingSet,
  repoMapFreshnessLine,
  resolveLevel,
  snapshotPath,
  workingSetPath,
} = require("./server.js");

const workdir = mkdtempSync(join(tmpdir(), "wu-repo-map-test-"));
mkdirSync(join(workdir, "src"));
writeFileSync(join(workdir, "src", "budget.rs"), "fn kept() {}\n");
const searchFixture = join(workdir, "search-fixture");
for (const directory of ["nested", "node_modules", ".hidden"]) {
  mkdirSync(join(searchFixture, directory), { recursive: true });
}
writeFileSync(join(searchFixture, "untracked.cpp"), "void bubbleSort() {}\n// bubbleSort helper\n");
writeFileSync(join(searchFixture, "nested", "needle.txt"), "nothing here\n");
writeFileSync(join(searchFixture, "node_modules", "ignored.js"), "bubbleSort dependency\n");
writeFileSync(join(searchFixture, ".hidden", "ignored.txt"), "bubbleSort hidden\n");
writeFileSync(join(searchFixture, "binary.bin"), Buffer.from("bubbleSort\0binary"));
writeFileSync(join(searchFixture, "large.txt"), `bubbleSort ${"x".repeat(1024 * 1024)}`);
process.chdir(workdir);

after(() => {
  process.chdir(tmpdir());
  rmSync(workdir, { recursive: true, force: true });
});

// A complete `stats` block, because `repo_wiki::snapshot::to_json` always writes
// all eight counters and the tests should model a real snapshot.
const stats = {
  considered: 10,
  parsed: 9,
  too_large: 0,
  unsupported: 0,
  unreadable: 0,
  over_budget: 0,
  file_limit: 0,
  vendored_skipped: 0,
};

/** @returns {import("./server.js").SnapshotDoc} */
function doc(overrides = {}) {
  return {
    version: 2,
    files: [],
    empty_files: [],
    stats,
    ...overrides,
  };
}

test("a path that is not on disk says so", () => {
  const text = renderSymbols(doc(), "src/typo.rs", {});
  assert.match(text, /is not on disk in this project/);
});

test("a file on disk but outside the snapshot points at the budget and files_only", () => {
  const text = renderSymbols(doc({ stats: { ...stats, over_budget: 4 } }), "src/budget.rs", {});
  assert.match(text, /exists on disk but is not in the repository map snapshot/);
  assert.match(text, /output budget/);
  assert.match(text, /larger budget/);
  assert.match(text, /`files_only`/);
});

test("a non-source path is rejected without touching the disk", () => {
  const text = renderSymbols(doc(), "docs/notes.md", {});
  assert.match(text, /is not a source file the repository map indexes/);
});

test("a parsed file with no definitions says it defines nothing", () => {
  const text = renderSymbols(doc({ empty_files: ["src/empty.rs"] }), "src/empty.rs", {});
  assert.match(text, /defines nothing/);
});

test("a vendored path explains that the map skips it", () => {
  const text = renderSymbols(doc(), "crates/wu/resources/agents/node_modules/pi/index.js", {});
  assert.match(text, /vendored or generated directory/);
});

test("the omitted-path cap mirrors the Rust renderer", () => {
  assert.equal(omittedPathLimit(1), 10);
  assert.equal(omittedPathLimit(5), 10);
  assert.equal(omittedPathLimit(6), 20);
  assert.equal(omittedPathLimit(40), 20);
});

/**
 * @param {string | undefined} generatedAt
 * @param {import("./server.js").DiagnosticItem[]} items
 * @returns {import("./server.js").DiagnosticsDoc}
 */
function diagnosticsDoc(generatedAt, items) {
  return { version: 1, project: "/work", generated_at: generatedAt, items };
}

/**
 * @param {string} path
 * @param {number} line
 * @param {"error" | "warning" | "info"} severity
 * @returns {import("./server.js").DiagnosticItem}
 */
function diagnosticItem(path, line, severity) {
  return { path, line, column: 3, severity, code: "", message: `${severity} here`, source: "rust-analyzer" };
}

test("the header says how old the diagnostics snapshot is", () => {
  const age = 12 * 1000;
  const text = renderDiagnostics(
    diagnosticsDoc(new Date(Date.now() - age).toISOString(), [
      diagnosticItem("src/a.rs", 2, "error"),
      diagnosticItem("src/a.rs", 4, "warning"),
      diagnosticItem("src/a.rs", 5, "info"),
    ]),
    { limit: 50 },
  );
  assert.match(text, /^Snapshot written 1[12]s ago · 3 diagnostics in 1 file$/m);
  assert.match(text, /^1 error, 1 warning, 1 info, showing all 3\.$/m);
});

test("an old snapshot is called out instead of passed off as current", () => {
  const age = 7 * 60 * 1000;
  const text = renderDiagnostics(
    diagnosticsDoc(new Date(Date.now() - age).toISOString(), [
      diagnosticItem("src/a.rs", 2, "warning"),
    ]),
    { limit: 50 },
  );
  assert.match(text, /^Snapshot is 7m old; ask the user to refresh the Problems panel · 1 diagnostic in 1 file$/m);
});

test("a snapshot without a timestamp keeps listing its diagnostics", () => {
  const text = renderDiagnostics(
    diagnosticsDoc(undefined, [diagnosticItem("src/a.rs", 2, "error")]),
    { limit: 50 },
  );
  assert.doesNotMatch(text, /Snapshot/);
  assert.match(text, /^- src\/a\.rs:2:3 error error here$/m);
});

test("a stale snapshot asks Wu to refresh instead of showing old diagnostics", () => {
  const previousAgentDir = process.env.PI_CODING_AGENT_DIR;
  const agentDir = mkdtempSync(join(tmpdir(), "wu-diag-refresh-"));
  process.env.PI_CODING_AGENT_DIR = agentDir;
  try {
    const refreshPath = diagnosticsRefreshPath();
    assert.ok(refreshPath);
    const snapshotPath = refreshPath.replace(/\.refresh$/, ".json");
    mkdirSync(dirname(snapshotPath), { recursive: true });

    const old = diagnosticsDoc(new Date(Date.now() - 7 * 60 * 1000).toISOString(), [
      diagnosticItem("src/a.rs", 2, "error"),
    ]);
    writeFileSync(snapshotPath, JSON.stringify(old));
    const stale = callTool("diagnostics", {});
    assert.ok(stale);
    assert.match(stale.content[0].text, /Wu has been asked to refresh it/);
    assert.match(readFileSync(refreshPath, "utf8"), /^\d+$/m);

    rmSync(refreshPath);
    const fresh = diagnosticsDoc(new Date().toISOString(), [
      diagnosticItem("src/a.rs", 2, "error"),
    ]);
    writeFileSync(snapshotPath, JSON.stringify(fresh));
    const current = callTool("diagnostics", {});
    assert.ok(current);
    assert.match(current.content[0].text, /^Snapshot written/m);
    assert.match(current.content[0].text, /^- src\/a\.rs:2:3 error error here$/m);
    assert.equal(existsSync(refreshPath), false);
  } finally {
    if (previousAgentDir === undefined) delete process.env.PI_CODING_AGENT_DIR;
    else process.env.PI_CODING_AGENT_DIR = previousAgentDir;
    rmSync(agentDir, { recursive: true, force: true });
  }
});

/**
 * @param {import("./server.js").SnapshotDoc} map
 * @param {number} now
 * @returns {string}
 */
function freshnessLineOrFail(map, now) {
  const line = repoMapFreshnessLine(map, now);
  assert.ok(line, "the map has a timestamp, so the age line must exist");
  return line;
}

test("the repo map says how old it is", () => {
  const now = Date.now();
  const fresh = freshnessLineOrFail(
    doc({ generated_at: new Date(now - 12_000).toISOString() }),
    now,
  );
  assert.match(fresh, /^Map written \d+s ago\.$/);
  const stale = freshnessLineOrFail(
    doc({ generated_at: new Date(now - 3 * 60 * 60 * 1000).toISOString() }),
    now,
  );
  assert.match(stale, /^Map written 3h ago; the line numbers may be out of date/);
  assert.match(stale, /refresh the Repository Map panel/);
});

// A snapshot the IDE wrote before the field existed must still render.
test("a repo map without a timestamp prints no age line", () => {
  assert.equal(repoMapFreshnessLine(doc({ version: 1 }), Date.now()), null);
  assert.equal(repoMapFreshnessLine(doc({ generated_at: "not a date" }), Date.now()), null);
});

test("the age line stays out of the 30-minute stale boundary", () => {
  const now = Date.now();
  assert.doesNotMatch(
    freshnessLineOrFail(doc({ generated_at: new Date(now - 29 * 60 * 1000).toISOString() }), now),
    /out of date/,
  );
  assert.match(
    freshnessLineOrFail(doc({ generated_at: new Date(now - 30 * 60 * 1000).toISOString() }), now),
    /out of date/,
  );
});

/**
 * Write a snapshot where the server reads it, then call a tool exactly as the
 * agent would. The helpers above call `repoMapFreshnessLine` directly and would
 * stay green even if `callTool` forgot to wrap one of its two pages.
 * @param {import("./server.js").SnapshotDoc} map
 * @param {string} tool
 * @param {Record<string, unknown>} args
 * @returns {string}
 */
function textFromTool(map, tool, args) {
  const previousAgentDir = process.env.PI_CODING_AGENT_DIR;
  const agentDir = mkdtempSync(join(tmpdir(), "wu-map-age-"));
  process.env.PI_CODING_AGENT_DIR = agentDir;
  try {
    const path = snapshotPath();
    assert.ok(path, "the test sets PI_CODING_AGENT_DIR, so the snapshot has a path");
    mkdirSync(dirname(path), { recursive: true });
    writeFileSync(path, JSON.stringify(map));
    const result = callTool(tool, args);
    assert.ok(result, "repo_map and symbols both answer when a snapshot exists");
    return result.content[0].text;
  } finally {
    if (previousAgentDir === undefined) delete process.env.PI_CODING_AGENT_DIR;
    else process.env.PI_CODING_AGENT_DIR = previousAgentDir;
    rmSync(agentDir, { recursive: true, force: true });
  }
}

const page = doc({
  generated_at: new Date().toISOString(),
  files: [{ path: "src/budget.rs", symbols: [{ name: "kept", line: 1, kind: "function" }] }],
});

/** @type {Array<[string, Record<string, unknown>]>} */
const textTools = [
  ["repo_map", {}],
  ["symbols", { path: "src/budget.rs" }],
];

test("both repo_map and symbols open with the age and a blank line", () => {
  for (const [tool, args] of textTools) {
    const text = textFromTool(page, tool, args);
    assert.match(text, /^Map written \d+s ago\.\n\n/, `${tool} must prefix the page`);
    assert.match(text, /kept/, `${tool} must still render the page`);
  }
});

test("a stale snapshot names the panel in both tools, without waiting for a wrong-looking line", () => {
  const stale = {
    ...page,
    generated_at: new Date(Date.now() - 3 * 60 * 60 * 1000).toISOString(),
  };
  for (const [tool, args] of textTools) {
    const text = textFromTool(stale, tool, args);
    assert.match(text, /^Map written 3h ago;/, `${tool} must say how old the map is`);
    assert.match(
      text,
      /refresh the Repository Map panel before relying on them/,
      `${tool} must ask for a refresh unconditionally`,
    );
  }
});

test("a snapshot without a timestamp does not start with an age line", () => {
  for (const [tool, args] of textTools) {
    const text = textFromTool(doc({ files: page.files }), tool, args);
    assert.doesNotMatch(text, /^Map written/, `${tool} must leave a version-1 page alone`);
    assert.match(text, /kept/, `${tool} must still render the page`);
  }
});

// An opt-in level never changes the paged `full` rendering: it selects one of
// two smaller renderers, and an unknown level falls back to the default.
const layered = doc({
  generated_at: new Date().toISOString(),
  files: [
    {
      path: "src/main.rs",
      dep_paths: ["src/lib.rs"],
      symbols: [
        { name: "main", line: 1, kind: "function" },
        { name: "CONFIG", line: 3, kind: "constant" },
      ],
    },
    {
      path: "src/lib.rs",
      symbols: [{ name: "library", line: 2, kind: "function" }],
    },
  ],
  empty_files: ["src/empty.rs"],
});

test("resolveLevel prefers an explicit level, then the IDE, then full", () => {
  assert.equal(resolveLevel("outline", { version: 1, open: [], dirty: [], level: "working_set" }), "outline");
  assert.equal(resolveLevel(undefined, { version: 1, open: [], dirty: [], level: "working_set" }), "working_set");
  assert.equal(resolveLevel("bogus", { version: 1, open: [], dirty: [], level: "outline" }), "full");
  assert.equal(resolveLevel(undefined, { version: 1, open: [], dirty: [] }), "full");
});

test("the outline names directories, representatives, empty files and dependency edges", () => {
  const text = renderOutline(layered, {
    limit: 40,
    offset: 0,
    filesOnly: false,
    includeLocals: false,
  });
  assert.match(text, /^## Outline\n/);
  assert.match(text, /3 files, 1 dependency edges \(budget 2000 chars\)\./);
  assert.match(text, /src\/\n  main\.rs — function main \(1\)、constant CONFIG \(3\) → src\/lib\.rs\n/);
  assert.match(text, /  lib\.rs — function library \(2\)\n/);
  assert.match(text, /  empty\.rs — parsed, but defines nothing\n/);
});

test("the working set renders full symbols and the resolved dependency target", () => {
  const text = renderWorkingSet(
    layered,
    { limit: 40, offset: 0, filesOnly: false, includeLocals: false },
    ["./src/main.rs"],
    undefined,
  );
  assert.match(text, /^## Working set\n/);
  assert.match(text, /1 files requested, 1 dependency files included, 0 not in the map/);
  assert.match(text, /`src\/main\.rs`\n- function main \(line 1\)/);
  assert.match(text, /`src\/lib\.rs` \(dependency\)\n- function library \(line 2\)/);
  assert.match(text, /Diagnostics: no diagnostics snapshot available\./);
  assert.doesNotMatch(text, /empty\.rs/);
});

test("repo_map dispatches outline and working_set levels as the agent asks", () => {
  const outline = textFromTool(layered, "repo_map", { level: "outline" });
  assert.match(outline, /## Outline\n/);
  assert.match(outline, /→ src\/lib\.rs/);

  const working = textFromTool(layered, "repo_map", {
    level: "working_set",
    paths: ["src/main.rs"],
  });
  assert.match(working, /## Working set\n/);
  assert.match(working, /`src\/lib\.rs` \(dependency\)/);

  const fallback = textFromTool(layered, "repo_map", { level: "unexpected" });
  assert.match(fallback, /## Repository map\n/);
});

test("the panel's working-set snapshot supplies the level, paths and diagnostics", () => {
  const previousAgentDir = process.env.PI_CODING_AGENT_DIR;
  const agentDir = mkdtempSync(join(tmpdir(), "wu-working-set-"));
  process.env.PI_CODING_AGENT_DIR = agentDir;
  try {
    const mapPath = snapshotPath();
    assert.ok(mapPath);
    mkdirSync(dirname(mapPath), { recursive: true });
    writeFileSync(mapPath, JSON.stringify(layered));

    const workingSetFilePath = workingSetPath();
    assert.ok(workingSetFilePath);
    mkdirSync(dirname(workingSetFilePath), { recursive: true });
    writeFileSync(
      workingSetFilePath,
      JSON.stringify({ version: 1, open: ["src/main.rs"], dirty: [], level: "working_set" }),
    );
    assert.equal(loadWorkingSet().level, "working_set");

    const refreshPath = diagnosticsRefreshPath();
    assert.ok(refreshPath);
    const diagnosticsPath = refreshPath.replace(/\.refresh$/, ".json");
    mkdirSync(dirname(diagnosticsPath), { recursive: true });
    writeFileSync(
      diagnosticsPath,
      JSON.stringify({
        version: 1,
        generated_at: new Date().toISOString(),
        items: [
          {
            path: "src/main.rs",
            line: 2,
            column: 1,
            severity: "error",
            code: "E0308",
            message: "mismatched types",
            source: "rustc",
          },
        ],
      }),
    );

    const result = callTool("repo_map", {});
    assert.ok(result);
    const text = result.content[0].text;
    assert.match(text, /## Working set\n/);
    assert.match(text, /`src\/main\.rs`\n- function main \(line 1\)/);
    assert.match(text, /- src\/main\.rs:2:1 error \(E0308\) mismatched types/);

    // An explicit level overrides the one the IDE chose.
    const full = callTool("repo_map", { level: "full" });
    assert.ok(full);
    assert.match(full.content[0].text, /## Repository map\n/);
  } finally {
    if (previousAgentDir === undefined) delete process.env.PI_CODING_AGENT_DIR;
    else process.env.PI_CODING_AGENT_DIR = previousAgentDir;
    rmSync(agentDir, { recursive: true, force: true });
  }
});

test("a missing or malformed working-set snapshot is only an empty hint", () => {
  const previousAgentDir = process.env.PI_CODING_AGENT_DIR;
  const agentDir = mkdtempSync(join(tmpdir(), "wu-working-set-missing-"));
  process.env.PI_CODING_AGENT_DIR = agentDir;
  const expected = { version: 1, open: [], dirty: [] };
  try {
    assert.deepEqual(loadWorkingSet(), expected);
    const path = workingSetPath();
    assert.ok(path);
    mkdirSync(dirname(path), { recursive: true });
    writeFileSync(path, "{not json");
    assert.deepEqual(loadWorkingSet(), expected);
    writeFileSync(path, JSON.stringify({ version: 99, open: [], dirty: [] }));
    assert.deepEqual(loadWorkingSet(), expected);
  } finally {
    if (previousAgentDir === undefined) delete process.env.PI_CODING_AGENT_DIR;
    else process.env.PI_CODING_AGENT_DIR = previousAgentDir;
    rmSync(agentDir, { recursive: true, force: true });
  }
});

// The IDE renders the same page in Rust (`repo_wiki::symbol_map`) from the same
// snapshot, and both sides compare against these golden files, so a change to
// one renderer without the other fails here or in
// `crates/repo_wiki/tests/repo_map_pages.rs`.
//
// `require`, not `JSON.parse(readFileSync(...))`: a `require`d JSON keeps the
// shape it was written with, so the annotation below is a real check against
// `SnapshotDocV2` — a field renamed in Rust or in `server.js` fails
// `script/check-mcp-types` instead of quietly rendering a page without it.
const fixtures = join(__dirname, "../../../../../../crates/repo_wiki/tests/fixtures/repo-map");
/** @type {import("./server.js").SnapshotDocV2} */
const snapshot = require("../../../../../../crates/repo_wiki/tests/fixtures/repo-map/snapshot.json");

/** @type {[string, import("./server.js").RepoMapOptions][]} */
const pages = [
  ["limit-1", { limit: 1, offset: 0, filesOnly: false, includeLocals: false }],
  ["limit-10", { limit: 10, offset: 0, filesOnly: false, includeLocals: false }],
  ["limit-40", { limit: 40, offset: 0, filesOnly: false, includeLocals: false }],
  ["files-only", { limit: 10, offset: 0, filesOnly: true, includeLocals: false }],
  ["offset-past-end", { limit: 40, offset: 51, filesOnly: false, includeLocals: false }],
];

test("the fallback ordering note and the version are the ones the IDE writes", () => {
  // The IDE scales its cap to the repository (51 files here give 3); the
  // fallback cannot know the size, so it names the rule without a number.
  assert.match(snapshot.order, /shared by more than 3 files/);
  assert.equal(
    DEFAULT_ORDER,
    snapshot.order.replace(/shared by more than \d+ files/, "shared by too many files"),
  );
  // The fixture is the only place the two implementations agree on the version;
  // without this, bumping `SNAPSHOT_VERSION` here would ship a server that
  // refuses every snapshot the IDE writes.
  assert.equal(snapshot.version, SNAPSHOT_VERSION);
});

for (const [name, options] of pages) {
  test(`renders ${name} exactly like the IDE`, () => {
    const golden = readFileSync(join(fixtures, `${name}.md`), "utf8");
    assert.equal(renderRepoMap(snapshot, options), golden);
  });
}

test("an offset past the end says so instead of reversing the range", () => {
  const text = renderRepoMap(snapshot, { limit: 40, offset: snapshot.files.length });
  assert.match(text, /showing 0 of 51 files \(offset 51 is past the end; use an offset below 51\)/);
  assert.doesNotMatch(text, /showing 52/);
});

test("the coverage line names both parsed files and files with definitions", () => {
  const text = renderRepoMap(snapshot, { limit: 1, offset: 0, filesOnly: false, includeLocals: false });
  assert.match(
    text,
    /^Parsed 52 \/ 60 candidate files \(5 unsupported language, 2 over 1024 KiB, 1 unreadable\); 51 with definitions\.$/m,
  );
  assert.match(text, /^showing 1–1 of 51 files with definitions\.$/m);
});

/** @param {Record<string, unknown>} args @returns {string} */
function searchText(args) {
  const result = callTool("search", args);
  assert.ok(result);
  return result.content[0].text;
}

test("search finds text in an untracked file and names its lines", () => {
  const text = searchText({ query: "bubbleSort", path: "search-fixture" });
  assert.match(text, /^2 matches for `bubbleSort` in \d+ files scanned\./m);
  assert.match(text, /`search-fixture\/untracked\.cpp`/);
  assert.match(text, /- line 1: void bubbleSort\(\) \{\}/);
  assert.match(text, /- line 2: \/\/ bubbleSort helper/);
});

test("search matches a file name even when its text does not", () => {
  const text = searchText({ query: "needle", path: "search-fixture" });
  assert.match(text, /`search-fixture\/nested\/needle\.txt`/);
  assert.match(text, /- file name/);
});

test("search skips vendored, hidden, binary and oversized files", () => {
  const text = searchText({ query: "bubbleSort", path: "search-fixture" });
  for (const name of ["ignored.js", "ignored.txt", "binary.bin", "large.txt"]) {
    assert.doesNotMatch(text, new RegExp(name.replace(".", "\\.")));
  }
});

test("search is case-sensitive and says when there is nothing to find", () => {
  const text = searchText({ query: "BUBBLESORT", path: "search-fixture" });
  assert.match(text, /^No matches for `BUBBLESORT` in \d+ files searched\./m);
});

test("search stops at the requested limit and says so", () => {
  const text = searchText({ query: "bubbleSort", path: "search-fixture", limit: 1 });
  assert.match(text, /^1 match for `bubbleSort`/m);
  assert.match(text, /Showing the first 1; raise `limit`/);
  assert.doesNotMatch(text, /- line 2:/);
});

test("search rejects an empty query and a path outside the project", () => {
  assert.match(searchText({ query: "   " }), /Pass a non-empty `query`/);
  assert.match(
    searchText({ query: "bubbleSort", path: "../" }),
    /`path` must be inside the project root/,
  );
  assert.match(
    searchText({ query: "bubbleSort", path: "search-fixture/untracked.cpp" }),
    /is not a directory/,
  );
});


test("search keeps exact CRLF line numbers and a final line without a newline", () => {
  const directory = join(searchFixture, "line-endings");
  mkdirSync(directory);
  writeFileSync(join(directory, "sample.txt"), "first\r\nneedle\r\nthird\r\nneedle");
  const text = searchText({ query: "needle", path: "search-fixture/line-endings" });
  assert.match(text, /- line 2: needle\n- line 4: needle/);
  assert.doesNotMatch(text, /- line 1:/);
});

test("search rejects a scoped directory link outside the project", (t) => {
  const outside = mkdtempSync(join(tmpdir(), "wu-repo-map-external-"));
  const link = join(workdir, "external");
  try {
    writeFileSync(join(outside, "sentinel.txt"), "must-not-be-searched\n");
    try {
      symlinkSync(outside, link, "junction");
    } catch (error) {
      // Windows can deny permission to create links on some test runners.
      if (process.platform === "win32") {
        t.skip("Directory links are not available in this environment.");
        return;
      }
      throw error;
    }
    assert.match(searchText({ query: "must-not-be-searched", path: "external" }),
      /`path` must be inside the project root/);
  } finally {
    rmSync(link, { recursive: true, force: true });
    rmSync(outside, { recursive: true, force: true });
  }
});
