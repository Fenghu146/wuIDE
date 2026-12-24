# Contributing to WuIDE

WuIDE is a fork of [dstrml/wu](https://github.com/dstrml/wu) and is maintained by a
very small number of people. This document is the single entry point for
contributing: it points at the existing documents instead of repeating them, and
it records the conventions that are already in use rather than inventing new
ones.

## What is already written down

| Document | What it covers |
| --- | --- |
| [AGENTS.md](AGENTS.md) | Rust and GPUI coding rules, the runtime traps, PR hygiene, and the rules that every agent session reads. |
| [docs/PARALLEL-DEV.md](docs/PARALLEL-DEV.md) | How several threads work in this repository at the same time: worktrees, target directories, leases, merge checks. |
| [FORK.md](FORK.md) | Every change this fork carries relative to upstream, including the agent runtimes and the icon/licensing notes. |
| [SYNC.md](SYNC.md) | How the fork tracks upstream, and the list of files that conflict most often when syncing. |
| [SECURITY.md](SECURITY.md) | How to report a security issue privately. |
| [NOTICE](NOTICE) | The upstream chain and attribution. |
| [docs/ENGINEERING-REVIEW.zh-CN.md](docs/ENGINEERING-REVIEW.zh-CN.md) | Engineering review notes in Chinese. |
| [docs/INSTALL.md](docs/INSTALL.md), [docs/memory-benchmark.md](docs/memory-benchmark.md) | Installation and memory benchmark notes. |

If a rule lives in one of those files, this document does not repeat it; it
points at it.

## Before you start

The main checkout is shared and is used for merging, tagging and releasing. Do
not edit files in it. Give yourself a worktree instead:

```sh
git -C "D:/wuIDE-main/wuIDE-main" worktree add "D:/wuIDE-main/my-worktree" -b my-branch origin/main
```

Builds must not share a target directory. Set your own:

```powershell
$env:CARGO_TARGET_DIR = "D:\cargo-target\<name>"
```

When you touch files that another thread may be working on, claim a lease so the
collision is visible before it happens:

```sh
script/lease claim crates/<crate> --note "what you are changing"
script/lease release --all-mine
```

Before merging, tagging or releasing, run the official gate:

```sh
./script/pre-merge-check
```

See [docs/PARALLEL-DEV.md](docs/PARALLEL-DEV.md) for the full workspace
conventions and the reasoning behind them.

## Toolchain and common scripts

The Rust toolchain is pinned by [rust-toolchain.toml](rust-toolchain.toml);
formatting rules live in [rustfmt.toml](rustfmt.toml) and lint configuration in
[clippy.toml](clippy.toml).

| Command | What it does |
| --- | --- |
| `script/linux` | Installs the Linux system dependencies the workspace needs. |
| `script/clippy` | The lint entry point. Use it instead of `cargo clippy`: it adds `--release --all-targets --all-features -- --deny warnings`. Locally it also runs `cargo-shear`, `typos` and `buf` when those tools are installed. |
| `script/dependency-audit` | Runs [cargo-deny](https://github.com/EmbarkStudios/cargo-deny) with [deny.toml](deny.toml). Skips itself when cargo-deny is not installed. |
| `script/check-translations` | Checks that user-facing strings exist in English and Simplified Chinese. |
| `script/sync-upstream` | Summarises what is missing from upstream and where the conflicts are. |
| `script/fetch-agent-runtimes`, `script/verify-agent-runtimes` | Fetch and verify the bundled agent runtimes from the digest manifest. |
| `script/bundle-mac`, `script/bundle-linux`, `script/bundle-windows.ps1` | Packaging entry points. |
| `script/pre-merge-check` | The gate that has to pass before a merge, a tag or a release. |

On Linux the scripts run under bash. On this machine bash is WSL, so run them
with `"C:\Program Files\Git\bin\bash.exe"`.

## Pull requests

### Title

PR titles are imperative sentences, not conventional-commit strings. This is the
rule in [AGENTS.md](AGENTS.md) and it is not negotiable for this repository:

- Use a clear, correctly capitalized, imperative title, for example `Fix crash in project panel`.
- Do not use conventional commit prefixes (`fix:`, `feat:`, `docs:`, ...) in the title.
- Do not end the title with punctuation.
- Optionally prefix the title with a crate name when one crate is the clear scope, for example `git_ui: Add history view`.

### What the template asks for

The PR template ([.github/pull_request_template.md](.github/pull_request_template.md))
asks for the following, and a reviewer will look for all of it:

| Section | What to put in it |
| --- | --- |
| `Objective` | What the PR does and which issue it closes (`Fixes #X`). |
| `Solution` | How the objective is achieved. |
| `Change Type` | One or more of: Feature, Fix, Refactor, Chore, Docs. |
| `Testing` | The commands you ran locally and their results, plus how a reviewer can reproduce them. |
| `Self-Review Checklist` | The six review items, including the two new ones: CI is wired in and the relevant checks are green, and the locally run commands are listed in `Testing`. |
| `Showcase` | Optional; only for visual or user-facing changes. |
| `Release Notes` | The last section of the body, formatted exactly as: a blank line after the heading, then one bullet (`- Added ...`, `- Fixed ...`, `- Improved ...`, or `- N/A` for docs-only and other non-user-facing changes). |

User-facing changes need an entry under `Unreleased` in
[.github/release/CHANGELOG.md](.github/release/CHANGELOG.md); the release workflow
fails when a released version has no matching section.

### Checks that run on a PR

Every pull request against `main` triggers the `pr-checks` workflow:

| Check | What it covers |
| --- | --- |
| `clippy, tests, translations` | `script/clippy` over the whole workspace, the translation strings check, and the unit tests of `markdown`, `agent_harness`, `agent_chat` and `repo_wiki`, plus the repository map MCP server tests. The MCP type check and the dependency audit run advisory inside this job. |
| `crate tests` | Unit tests for 19 non-GUI crates; see [the CI test matrix](docs/ci-nightly-crate-tests.md). |
| `rustfmt` | `cargo fmt --all --check`. This one is advisory today: the workspace is not formatted yet, so the job reports a warning instead of blocking the PR. It becomes a required check once the tree has been formatted. |
| `runtime fetch proof` | Fetches the agent runtimes from the digest manifest and verifies the fetched tree. |

The repository does not have branch protection or a ruleset yet, so a green run is
a convention rather than an enforced gate. Setting the required status checks
up is planned separately; when it happens, the checks above are the ones that
should become required.

## Issues

Discussions are disabled in this repository. Issues carry the requests instead:

- [Report a bug](.github/ISSUE_TEMPLATE/10_bug_report.yml)
- [Report a crash](.github/ISSUE_TEMPLATE/11_crash_report.yml)
- [Feature request](.github/ISSUE_TEMPLATE/feature-request.yml)

The feature request template asks for the problem, the proposed behaviour, the
alternatives you considered and a rough scope. Priority is expressed with the
`priority/p0` .. `priority/p3` labels, and the type of work with the category
labels (`bug`, `enhancement`, `epic`, `documentation`, `dependencies`, `rust`,
`github_actions`). Milestones group the work into delivery slices.

## Dependencies

- The Rust workspace lives at the repository root and `Cargo.lock` is committed.
- The bundled agent runtimes are npm packages; their lockfile is
  `crates/wu/resources/agents/package-lock.json`, and the runtime manifest next to
  it (`RUNTIMES.json`) is the single source of truth for versions and digests.
- Dependabot covers `cargo`, `npm` and `github-actions`. The cargo updates are
  grouped separately for patch and minor bumps, with major bumps kept
  individual for review. Cargo does not distinguish development and production
  dependencies for grouping.
- Dependency advisories are checked with `script/dependency-audit` (cargo-deny,
  configured in `deny.toml`). The script skips itself when cargo-deny is not
  installed, and it reports without failing by default: the workspace still
  pulls in crates with published advisories, so the findings have to be
  triaged before the audit can become a gate. Run `WU_AUDIT_STRICT=1
  script/dependency-audit` to make the findings fail.

## Commit and branch naming

The numbers below were measured on `main` at `5f7fdd22` over the last 100
commits. They describe what the history looks like; they are not a rule the
tooling enforces.

| Observation | Count |
| --- | --- |
| Commits with a conventional prefix (`type:` / `type(...)`) | 2, both `chore:` |
| Commits with a `feat:` or `fix:` prefix | 0 |
| Merge commits | 38 (35 `Merge branch '<name>'`, 3 `Merge pull request #N`) |
| Branch prefixes used by those merges | `feat/` 15, `fix/` 8, `refactor/` 4, `docs/` 3, `ci/` 2, `chore/` 1, `sync/` 1, `test/` 1 |
| Authors | `Fenghu146` 92, `dependabot[bot]` 8 |

Suggested conventions, building on what the history already does:

- Branch names use a slash prefix: `feat/`, `fix/`, `refactor/`, `chore/`,
  `docs/`, `ci/`, `test/`, `sync/`, `release/`. The prefix says what kind of
  change the branch carries; the rest of the name is free-form.
- Commit messages may use a conventional prefix (`feat:`, `fix:`, `chore:`). The
  history does this rarely today, and the PR title keeps the imperative form
  required by [AGENTS.md](AGENTS.md) - the two are not the same thing and the
  title wins.
- Merges that land directly on `main` keep the branch name in the merge commit,
  which is what makes the history above readable. If you merge through a pull
  request instead, the merge commit records the PR number.
- Upstream syncs get their own `sync/` branch and a `sync/upstream-<sha>` tag,
  see below.

## Working with upstream

WuIDE is a fork of [dstrml/wu](https://github.com/dstrml/wu) and keeps the
`upstream` remote configured. The details are in [SYNC.md](SYNC.md); the short
version:

- Check what is missing with `script/sync-upstream` (add `--fetch` to update the
  remote refs first).
- Merge upstream with `git merge upstream/main`, not with `rebase`: the fork has a
  long history and rebasing rewrites it, which loses the `sync/*` markers that
  make the fork boundary visible.
- Tag the merge with `sync/upstream-$(git rev-parse --short upstream/main)`.
- Do not merge upstream casually. The current gap (1.2.2 to 1.8.0) is large, and
  [SYNC.md](SYNC.md) lists the ten files that conflict most often. Work through
  them as a dedicated change.
- New user-facing text has to exist in English and Simplified Chinese, and the
  translation check gates the release.

## Licensing

WuIDE is distributed under GPL-3.0-or-later, with Apache-2.0 components where
marked; the full texts are [LICENSE](LICENSE), [LICENSE-GPL](LICENSE-GPL) and
[LICENSE-APACHE](LICENSE-APACHE), and [NOTICE](NOTICE) records the upstream
attribution. The fork also carries its own trademark and icon notes, which are
listed in [FORK.md](FORK.md). Contributions are accepted under the same terms.

## Security

Do not open a public issue for a security problem. [SECURITY.md](SECURITY.md)
describes the private reporting channel and what is in scope.

## Checklist before you open a PR

- [ ] The change is in its own worktree and its own branch, with a slash-prefixed branch name.
- [ ] `script/clippy` passes.
- [ ] `script/check-translations` passes if user-facing text changed.
- [ ] The PR title is imperative, has no conventional prefix and no trailing punctuation.
- [ ] The PR body fills in every template section, including `Change Type`, the locally run commands and their results, and the `Release Notes` section.
- [ ] User-facing changes have an `Unreleased` entry in `.github/release/CHANGELOG.md`.
- [ ] `./script/pre-merge-check` passes before the merge.