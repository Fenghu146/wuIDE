# Crates that do not run on every pull request

The pull request gate in `.github/workflows/pr-checks.yml` runs the crate
tests that need no window, no network and no platform toolchain. The crates
listed here are left out on purpose, with the reason for each one.

This file is the checklist for a nightly workflow: it is not wired up yet.
Building that workflow is a separate step, and it should keep the same
`Swatinem/rust-cache@v2` and `./script/linux` setup as the pull request
gate.

## Why they are not in the pull request gate

| Crate | Reason |
| --- | --- |
| `project` | 393 test attributes, most of them drive a real file watcher and a git repository. Slow and timing sensitive. |
| `project_panel` | 138 test attributes on top of `project`, and it is a panel crate, so it needs the UI layer. |
| `debugger_ui` | A UI crate; its tests need the debugger surface to exist. |
| `worktree` | Creates and removes git worktrees, so it needs git and a writable checkout. |
| `text` | Needs the shaping and font stack of the host platform. |
| `git` | Runs against real git repositories and shells out to git. |
| `lsp` | Talks to language servers over stdio. |
| `dap` | Talks to debug adapters over stdio. |
| `terminal` | Needs a real pty and a shell, which differs per platform. |
| `auto_update` | Reaches the network to check for releases. |
| `editor` | Opens GPUI windows. The repository's `AGENTS.md` also warns that this crate crashes a desktop machine with an NVIDIA driver, so it stays out of every local run. |
| `languages` | Depends on `project`, `lsp` and `terminal`, so it inherits the same needs. |
| `code_runner` | Its 53 tests assert Windows command lines and drive paths such as `C:\work`, and the assertions carry no `cfg` guard, so 5 of them fail on Linux. The crate belongs on a Windows runner. |

## Measured cost of what did move into the gate

The numbers below come from running the gate exactly as the workflow runs
it, in a local worktree on Windows: every crate, in the order of the
workflow, each with its own compile step plus the test run. They are a cost
estimate, not a promise about the Linux runner.

| Crate | Wall clock | Result |
| --- | --- | --- |
| `time_format` | 83s | 22 passed |
| `scheduler` | 20s | 29 passed |
| `paths` | 82s | 8 passed |
| `i18n` | 19s | 12 passed |
| `node_runtime` | 15s | 20 passed |
| `collections` | 12s | 19 passed |
| `release_channel` | 40s | 1 passed |
| `cli` | 35s | 2 passed |
| `theme_importer` | 17s | 2 passed |
| `util` | 12s | 114 passed |
| `language_core` | 19s | 10 passed |
| `path` | 6s | 23 passed |
| `fuzzy` | 10s | 9 passed |
| `fuzzy_nucleo` | 34s | 25 passed |
| `sqlez` | 13s | 19 passed |
| `zlog` | 8s | 16 passed |
| `http_client` | 24s | 2 passed |
| `settings_content` | 34s | 32 passed, 1 ignored |
| `git_hosting_providers` | 102s | 119 passed |

The whole gate takes about 586 seconds on that machine, including the cold
compile of every dependency.

The first run of this gate on the Linux runner failed on `code_runner`, which
was the reason it left the gate. Its tests assert Windows command lines and
Windows paths without a `cfg` guard, so they pass on a Windows machine and
fail on Linux. Measuring on one platform was not enough to catch that.

The first crate of a group pays for the shared dependencies, so a crate that
looks slow in isolation is often cheap once the cache is warm. The Linux
runner also compiles from scratch, so expect the gate to take longer there
than these numbers suggest.

## Notes for whoever builds the nightly workflow

- The nightly run is the place for the crates above, and for the
  platform specific parts of the ones that are already in the gate.
- A nightly job that fails must not block a pull request, so it should
  report separately instead of gating the merge.
- Keep the cache key separate from the pull request gate so a nightly
  failure cannot poison the cache that the gate reads.
