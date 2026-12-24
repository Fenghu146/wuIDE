# Memory benchmarks: historical upstream comparison and WuIDE CI

The comparison below is historical upstream Wu 1.0.10 data, not a benchmark of the current WuIDE release. For this fork, see the separately measured [CI advisory regression](#ci-advisory-regression).

Wu used less settled process memory than Zed and VS Code in every measured stage of this comparison:

1. **Zed:** Wu used 9.0–10.0% less at idle and 6.7–58.2% less in the workspace workflow.
2. **VS Code:** Wu used 48% less at idle and 14.5–38.6% less in the workspace workflow.

Tested using the official Linux ARM64 releases of [Wu 1.0.10](https://github.com/dstrml/wu/releases/tag/v1.0.10), [Zed 1.21.0](https://github.com/zed-industries/zed/releases/tag/v1.21.0), and [VS Code 1.139.1](https://code.visualstudio.com/updates/v1_139).

> These are software-rendered Linux VPS results. All editors ran real graphical interfaces through Xvfb and Mesa llvmpipe, which renders on the CPU. The numbers are not estimates of memory use on a hardware-GPU desktop.

## Results

All values are **MiB of total process-tree PSS**, where lower is better. Totals include the editor and its running child processes. Each value is the median of three independent runs' settled-memory medians.

### Idle

| Scenario | VS Code | Zed | Wu | Less than VS Code | Less than Zed |
| --- | ---: | ---: | ---: | ---: | ---: |
| Welcome window | 743.5 | 420.4 | 382.5 | 48.5% | 9.0% |
| Repository open, no source file open | 725.2 | 423.7 | 381.2 | 47.4% | 10.0% |

### Workspace workflow

A snapshot of Wu's source repository, with language servers disabled to measure editor operations separately.

| Stage | VS Code | Zed | Wu | Less than VS Code | Less than Zed |
| --- | ---: | ---: | ---: | ---: | ---: |
| Open 20 source files | 826.2 | 554.3 | 516.9 | 37.4% | 6.7% |
| Edit, save, and scroll | 797.6 | 557.2 | 518.8 | 35.0% | 6.9% |
| Search the repository | 823.6 | 1395.3 | 582.9 | 29.2% | 58.2% |
| Navigate and search a large log | 1326.3 | 1633.9 | 832.7 | 37.2% | 49.0% |
| Generate terminal output | 1405.5 | 1664.4 | 862.8 | 38.6% | 48.2% |
| Close tabs, retaining project state | 1007.1 | 1631.0 | 860.9 | 14.5% | 47.2% |

The workflow performs 20 verified edit/save cycles, three targeted repository searches, navigation and search in a 200,000-line log (21.9 MiB), and 20,000 lines of integrated-terminal output. The terminal retains 10,000 lines of scrollback.

## How we measured

- **Host:** Ubuntu 26.04 ARM64 VM, 6 Neoverse-N1 vCPUs, 7.7 GiB RAM, 1280 × 800 virtual display, no GPU.
- **Isolation:** Fresh profiles and project copies for active runs. Automatic updates and telemetry disabled, no accounts signed in.
- **Sampling:** `/proc/PID/smaps_rollup` across each editor's process tree. Active runs: 10 s warmup, ~0.5 s sampling during workflows, then 5 s settle and 6 samples per stage. Idle runs: 30 s settle, then 10 samples at 1s.
- **Coverage:** 9 active sessions (54 stages, 2,435 samples) and 18 idle sessions (180 samples). Zero swap PSS in all measured processes.
- **Validation:** Matching input-file hashes, saved-edit checks, terminal completion, per-process accounting checks, and window screenshots.

## Scope and limitations

Software-rendering allocations contribute to these results. Hardware-GPU desktops, other operating systems, larger dependency graphs, signed-in AI features, debugging, and long editing sessions may behave differently.

## Reproduce

See the [benchmark runner](../script/memory-benchmark-linux.py). It supports Linux and requires Python 3.11+, Xvfb, `xauth`, `dbus-run-session`, `xdotool`, `xwininfo`, `xclip`, ImageMagick, and a working Vulkan driver.

## CI advisory regression

The [workflow](../.github/workflows/memory-regression.yml) turns cold start and peak memory into a recurring regression check. It is **advisory**: a threshold breach emits a GitHub Actions warning annotation and a warning row in the job summary, but never fails the job and never blocks a pull request.

### Fixed workload

[`memory-regression.json`](../script/memory-regression.json) pins the input repository and the operation sequence so runs are comparable:

- Fixture: commit `c0cf179d92d79a2f5e49cde52fe311c776642da9` of this repository, the four source files used above, and a generated 200,000-line `benchmark-large.log` (21.9 MiB).
- Operations, in order: **open** `crates/rope/src/rope.rs`, **search** for `pub struct Rope`, **scroll** `crates/editor/src/editor.rs`, then **large file** (open the log, search `request=123456` and page through it).
- Each run uses a fresh `--user-data-dir`; automatic updates, telemetry and language servers are disabled. Reported cold start is median wall-clock time from launching the executable until the script observes `Rendered first frame` in the log; the log-only `starting wu version` → `Rendered first frame` interval is recorded separately. Peak RSS is the largest sampled process-tree working set during the sequence, not Linux PSS.

### Results and warning thresholds

The last recorded pre-release WuIDE baseline below comes from the [2026-12-21 scheduled CI run](https://github.com/Fenghu146/wuIDE/actions/runs/50810503131), commit `5f7fdd2208502b33c87b4ad87f46279b8dd96b66`. Its raw `memory-regression.json` artifact reports three GUI launches on Windows Server 2022 (AMD64), with the pinned workload above. These values describe that commit and runner only, not version 1.6 or a comparative memory claim; repeat the benchmark on the release commit before reporting new figures.

| Metric | Historical comparison / recorded CI baseline | Warning threshold |
| --- | ---: | ---: |
| Settled idle PSS | 382.5 MiB | — |
| Search PSS | 582.9 MiB | — |
| Large-file PSS | 832.7 MiB | — |
| CI cold start (median) | 0.210 s (2026-12-21, 3 runs) | 8 s |
| CI peak RSS (largest sample) | 146.9 MiB (2026-12-21, 3 runs) | 900 MiB |

The limits are deliberately loose so a runner's normal variance does not produce noise. The comparison numbers are Linux PSS under software rendering; the CI job reports the Windows process-tree working set, so they are context rather than a directly comparable threshold. Each run writes its measured values to the job summary and to an uploaded `memory-regression.json` artifact; CI does not rewrite this file.

### Trigger strategy

`workflow_dispatch` plus a weekly schedule (Mondays at 05:31 UTC). A `release-fast` build and three GUI launches are too slow and too noisy to run on every pull request, and a non-required check on every PR trains reviewers to ignore it. The standalone startup benchmark keeps its blocking `--fail-over` gate; this workflow is a separate, non-blocking regression and never passes that gate.

### Reproduce locally

```sh
python script/startup-benchmark-windows.py --config script/memory-regression.json --dry-run
python script/startup-benchmark-windows.py --binary D:/cargo-target/release-fast/IDE.exe --config script/memory-regression.json --runs 3 --output regression.json
```

The command is Windows-only because it measures the process tree through PowerShell. The dry run prints the pinned fixture, the operations and the thresholds without launching the editor.
