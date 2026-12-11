#!/usr/bin/env python3
"""Measure cold-start time of Wu (or any editor) on Windows.

Two modes:

1. --log PATH        Parse an existing WuIDE.log for historical launches.
                     Reports the distribution of "starting wu" -> "Rendered
                     first frame" durations. Cheap, works retroactively, no
                     editor interaction.

2. --binary PATH     Launch the editor N times with a throwaway profile and
                     measure process start -> first frame directly, sampling
                     the process tree's private memory once the frame renders.
                     Use this for release-candidate measurements and CI.

3. --binary PATH --config FILE
                     Advisory regression: export a pinned fixture repository,
                     run a fixed open/search/scroll/large-file sequence, and
                     record cold-start time plus peak process-tree RSS. Exceeded
                     thresholds emit ::warning:: annotations but never fail.

The startup interval is the same pair of log lines the reliability module
emits: "starting wu version ..." and "workspace] Rendered first frame". When
launching directly, a temporary log is captured per run so both lines come
from the measured process only.

Typical usage:

    python script/startup-benchmark-windows.py --log "%LOCALAPPDATA%/WuIDE/logs/WuIDE.log"
    python script/startup-benchmark-windows.py --binary D:/cargo-target/release-fast/IDE.exe --runs 5
    python script/startup-benchmark-windows.py --config script/memory-regression.json --dry-run
    python script/startup-benchmark-windows.py --binary IDE.exe --config script/memory-regression.json
"""

import argparse
import datetime
import io
import json
import os
from pathlib import Path
import platform
import re
import shutil
import statistics
import subprocess
import sys
import tarfile
import threading
import time

# Logs use ISO timestamps with millisecond precision; keep the fraction so
# sub-second startups do not all collapse to "0s".
LOG_TIME = re.compile(
    r"(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d+)?)(?:\+\d\d:\d\d)?"
)
START_MARK = "starting wu version"
FRAME_MARK = "Rendered first frame"
MAX_STARTUP_SECONDS = 120.0
MIB = 1024 * 1024
OPERATION_KINDS = {"open", "search", "scroll", "large_file"}


def parse_times(text):
    """Return (start_time, first_frame_time) parsed from a log, or (None, None)."""
    start = frame = None
    for line in text.splitlines():
        if start is None and START_MARK in line:
            start = parse_log_time(line)
        elif frame is None and FRAME_MARK in line:
            frame = parse_log_time(line)
        if start is not None and frame is not None:
            break
    return start, frame


def parse_log_time(line):
    match = LOG_TIME.search(line)
    if not match:
        return None
    value = match.group(1)
    if "." not in value:
        value += ".000000"
    return datetime.datetime.strptime(value, "%Y-%m-%dT%H:%M:%S.%f")


def durations_from_log(path):
    """Pair every "starting wu" line with the next "Rendered first frame".

    A frame line that precedes any start (a second window of a running
    instance) is ignored. Durations beyond MAX_STARTUP_SECONDS indicate the
    frame line belongs to a different session and are dropped.
    """
    starts = []
    frame = None
    results = []
    with open(path, "rb") as handle:
        for raw in handle:
            line = raw.decode("utf-8", errors="replace")
            if START_MARK in line:
                frame = None
                starts.append(parse_log_time(line))
            elif FRAME_MARK in line and starts and starts[-1] is not None:
                frame = parse_log_time(line)
                duration = (frame - starts[-1]).total_seconds()
                if 0 <= duration <= MAX_STARTUP_SECONDS:
                    results.append((starts[-1], duration))
                frame = None
                starts.append(None)
    return results


def process_tree_metric_bytes(root_id, counter):
    """Sum a Windows memory counter over a process and all its descendants."""
    script = (
        "$ErrorActionPreference='SilentlyContinue';"
        "$ids=@(%d);"
        "$ids+= (Get-CimInstance Win32_Process | "
        "Where-Object { $_.ParentProcessId -in $ids }).ProcessId;"
        # second pass: grandchildren appeared while we were querying
        "$ids+= (Get-CimInstance Win32_Process | "
        "Where-Object { $_.ParentProcessId -in $ids }).ProcessId;"
        "(Get-Process -Id $ids | Measure-Object -Sum %s).Sum"
    ) % (root_id, counter)
    output = subprocess.run(
        ["powershell", "-NoProfile", "-Command", script],
        capture_output=True,
        text=True,
        timeout=30,
    )
    try:
        return int(output.stdout.strip())
    except ValueError:
        return None


def process_tree_private_bytes(root_id):
    """Sum private bytes over a process and all descendants via PowerShell."""
    return process_tree_metric_bytes(root_id, "PrivateMemorySize64")


def wait_for_frame(log_path, deadline):
    """Poll the fresh log until the first-frame line appears."""
    while time.monotonic() < deadline:
        try:
            text = log_path.read_text(encoding="utf-8", errors="replace")
        except OSError:
            time.sleep(0.1)
            continue
        _, frame = parse_times(text)
        if frame is not None:
            return frame
        time.sleep(0.05)
    return None


def load_regression_config(path):
    """Load and validate the advisory regression config."""
    config = json.loads(path.read_text(encoding="utf-8"))
    fixture = config.get("fixture")
    operations = config.get("operations")
    thresholds = config.get("thresholds")
    if not isinstance(fixture, dict) or not isinstance(operations, list) or not isinstance(thresholds, dict):
        raise ValueError(f"Invalid regression config: {path}")
    if not fixture.get("repository") or not fixture.get("ref") or not fixture.get("files"):
        raise ValueError("Regression config needs fixture.repository, fixture.ref and fixture.files")
    large_file = fixture.get("large_file")
    if not isinstance(large_file, dict) or not large_file.get("path") or not large_file.get("lines"):
        raise ValueError("Regression config needs fixture.large_file.path and fixture.large_file.lines")
    if not operations:
        raise ValueError("Regression config needs at least one operation")
    for operation in operations:
        if (not isinstance(operation, dict) or not operation.get("name")
                or operation.get("kind") not in OPERATION_KINDS):
            raise ValueError(f"Invalid regression operation: {operation}")
    for name in ("peak_rss_mib", "cold_start_s"):
        if name not in thresholds or not isinstance(thresholds[name], (int, float)):
            raise ValueError(f"Regression config needs a numeric thresholds.{name}")
    return config


def extract_fixture(repository, ref, files, large_file, destination):
    """Export the pinned fixture files and generate the deterministic large log."""
    archive = subprocess.run(
        ["git", "archive", ref], cwd=str(repository), capture_output=True, check=True,
    )
    workspace = destination / "workspace"
    workspace.mkdir(parents=True, exist_ok=True)
    wanted = {Path(path) for path in files}
    with tarfile.open(fileobj=io.BytesIO(archive.stdout)) as bundle:
        for member in bundle.getmembers():
            relative = Path(member.name)
            if relative.is_absolute() or ".." in relative.parts:
                raise ValueError(f"Unsafe fixture path: {member.name}")
            if relative not in wanted:
                continue
            target = workspace / relative
            target.parent.mkdir(parents=True, exist_ok=True)
            source = bundle.extractfile(member)
            if source is None:
                raise RuntimeError(f"Unreadable fixture file: {member.name}")
            with source, target.open("wb") as output:
                shutil.copyfileobj(source, output)
    for relative_path in files:
        if not (workspace / relative_path).is_file():
            raise RuntimeError(f"Fixture file missing from {ref}: {relative_path}")
    log_path = workspace / large_file["path"]
    log_path.parent.mkdir(parents=True, exist_ok=True)
    template = large_file["template"]
    with log_path.open("w", encoding="utf-8") as output:
        for number in range(int(large_file["lines"])):
            output.write(template.format(number=number) + "\n")
    subprocess.run(["git", "init", "-q", str(workspace)], check=True)
    subprocess.run(["git", "-C", str(workspace), "add", "."], check=True)
    subprocess.run([
        "git", "-C", str(workspace), "-c", "user.name=Memory Benchmark",
        "-c", "user.email=benchmark@localhost", "-c", "commit.gpgsign=false",
        "commit", "-qm", "Benchmark fixture",
    ], check=True, env={
        **os.environ,
        "GIT_AUTHOR_DATE": "2026-01-01T00:00:00Z",
        "GIT_COMMITTER_DATE": "2026-01-01T00:00:00Z",
    })
    return workspace


def write_benchmark_settings(profile):
    """Disable background work that would distort the regression numbers."""
    configuration = profile / "config"
    configuration.mkdir(parents=True, exist_ok=True)
    settings = {
        "auto_update": False,
        "telemetry": {"diagnostics": False, "metrics": False},
        "session": {"trust_all_worktrees": True},
        "enable_language_server": False,
        "preview_tabs": {"enabled": False},
    }
    (configuration / "settings.json").write_text(
        json.dumps(settings, indent=2) + "\n", encoding="utf-8"
    )


class PeakSampler:
    """Sample the process tree's working set while operations run."""

    def __init__(self, process_id, interval=0.5):
        self.process_id = process_id
        self.interval = interval
        self.peak_bytes = 0
        self.stop_event = threading.Event()
        self.thread = threading.Thread(target=self.sample, daemon=True)

    def sample(self):
        while not self.stop_event.is_set():
            value = process_tree_metric_bytes(self.process_id, "WorkingSet64")
            if value is not None and value > self.peak_bytes:
                self.peak_bytes = value
            self.stop_event.wait(self.interval)

    def __enter__(self):
        self.thread.start()
        return self

    def __exit__(self, exception_type, exception_value, traceback):
        self.stop_event.set()
        self.thread.join(timeout=5)
        return False


def send_keys(process_id, keys):
    """Send a keystroke string to the editor window via PowerShell SendKeys."""
    escaped = keys.replace("'", "''")
    script = (
        "$shell=New-Object -ComObject WScript.Shell;"
        "$shell.AppActivate(%d) | Out-Null;"
        "$shell.SendKeys('%s');"
    ) % (process_id, escaped)
    result = subprocess.run(
        ["powershell", "-NoProfile", "-Command", script],
        capture_output=True, text=True, timeout=15,
    )
    if result.returncode != 0:
        raise RuntimeError(f"SendKeys failed: {result.stderr.strip()}")


def paste_text(process_id, value):
    """Paste text through the clipboard so SendKeys does not reinterpret it."""
    escaped = value.replace("'", "''")
    script = (
        "Set-Clipboard -Value '%s';"
        "$shell=New-Object -ComObject WScript.Shell;"
        "$shell.AppActivate(%d) | Out-Null;"
        "$shell.SendKeys('^v');"
    ) % (escaped, process_id)
    result = subprocess.run(
        ["powershell", "-NoProfile", "-Command", script],
        capture_output=True, text=True, timeout=15,
    )
    if result.returncode != 0:
        raise RuntimeError(f"Clipboard paste failed: {result.stderr.strip()}")


def open_workspace_file(binary, profile, workspace, relative_path):
    """Open a fixture file in the running instance through its CLI."""
    subprocess.run(
        [str(binary), f"--user-data-dir={profile}", "--existing", str(workspace / relative_path)],
        cwd=str(workspace), stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        timeout=30, check=False,
    )


def run_operation(operation, binary, profile, workspace, process_id):
    """Perform one configured regression operation against the editor."""
    kind = operation["kind"]
    if kind == "open":
        open_workspace_file(binary, profile, workspace, operation["target"])
    elif kind == "search":
        send_keys(process_id, "^+f")
        time.sleep(0.5)
        paste_text(process_id, operation["query"])
        time.sleep(0.5)
        send_keys(process_id, "{ENTER}")
        time.sleep(2)
    elif kind == "scroll":
        open_workspace_file(binary, profile, workspace, operation["target"])
        for repeat_number in range(10):
            send_keys(process_id, "^{END}" if repeat_number % 2 == 0 else "^{HOME}")
            send_keys(process_id, "{PGUP}" if repeat_number % 2 == 0 else "{PGDN}")
    elif kind == "large_file":
        open_workspace_file(binary, profile, workspace, operation["target"])
        send_keys(process_id, "^f")
        paste_text(process_id, operation["query"])
        send_keys(process_id, "{ENTER}{ESC}")
        for repeat_number in range(5):
            send_keys(process_id, "^{END}" if repeat_number % 2 == 0 else "^{HOME}")
            send_keys(process_id, "{PGDN}" if repeat_number % 2 == 0 else "{PGUP}")


def print_regression_plan(config, binary, runs):
    """Print the resolved fixture and operation sequence without launching."""
    fixture = config["fixture"]
    print("Advisory memory/startup regression plan")
    print(f"  fixture repository: {fixture['repository']}")
    print(f"  fixture ref: {fixture['ref']}")
    for relative_path in fixture["files"]:
        print(f"  fixture file: {relative_path}")
    print(f"  large file: {fixture['large_file']['path']} ({fixture['large_file']['lines']} lines)")
    for operation in config["operations"]:
        detail = operation.get("target", operation.get("query", ""))
        print(f"  operation: {operation['name']} ({operation['kind']}) {detail}")
    print(f"  thresholds: cold start {config['thresholds']['cold_start_s']}s, "
          f"peak RSS {config['thresholds']['peak_rss_mib']} MiB")
    print(f"  binary: {binary or '(required when not dry-running)'}")
    print(f"  runs: {runs}")


def measure_launch(binary, runs, profile_root, keep_logs, regression=None):
    """Launch the editor against throwaway profiles; return per-run records."""
    records = []
    for run in range(1, runs + 1):
        profile = profile_root / f"run-{run:02d}"
        log_dir = profile / "logs"
        log_dir.mkdir(parents=True, exist_ok=True)
        workspace = None
        if regression is not None:
            fixture = regression["config"]["fixture"]
            write_benchmark_settings(profile)
            workspace = extract_fixture(
                regression["repository"], fixture["ref"], fixture["files"],
                fixture["large_file"], profile,
            )
        started = time.perf_counter()
        command = [str(binary), f"--user-data-dir={profile}"]
        if workspace is not None:
            command.append(str(workspace))
        process = subprocess.Popen(
            command,
            cwd=str(workspace or profile),
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        frame = wait_for_frame(log_dir / "WuIDE.log", time.monotonic() + 90)
        elapsed = time.perf_counter() - started
        memory = process_tree_private_bytes(process.pid)
        peak_bytes = 0
        if regression is not None:
            initial_working_set = process_tree_metric_bytes(process.pid, "WorkingSet64")
            if initial_working_set is not None:
                peak_bytes = initial_working_set
            with PeakSampler(process.pid) as sampler:
                for operation in regression["config"]["operations"]:
                    run_operation(operation, binary, profile, workspace, process.pid)
                time.sleep(0.5)
            peak_bytes = max(peak_bytes, sampler.peak_bytes)
        process.terminate()
        try:
            process.wait(timeout=10)
        except subprocess.TimeoutExpired:
            process.kill()
        first_frame = None
        if frame is not None:
            log_text = (log_dir / "WuIDE.log").read_text(encoding="utf-8", errors="replace")
            start, _ = parse_times(log_text)
            if start is not None:
                first_frame = round((frame - start).total_seconds(), 3)
        record = {
            "run": run,
            "startup_seconds": round(elapsed, 3),
            "first_frame_seconds": first_frame,
            "private_memory_mib": round(memory / MIB, 1) if memory else None,
        }
        if regression is not None:
            record["peak_rss_mib"] = round(peak_bytes / MIB, 1) if peak_bytes else None
        records.append(record)
        print(
            f"  run {run}: startup {record['startup_seconds']}s, "
            f"first frame {record['first_frame_seconds']}s, "
            f"private {record['private_memory_mib']} MiB" +
            (f", peak RSS {record['peak_rss_mib']} MiB" if regression is not None else ""),
            flush=True,
        )
        if not keep_logs:
            shutil.rmtree(profile, ignore_errors=True)
    return records


def summarize(values):
    if not values:
        return {}
    return {
        "runs": len(values),
        "median_s": round(statistics.median(values), 3),
        "min_s": round(min(values), 3),
        "max_s": round(max(values), 3),
        "p95_s": round(sorted(values)[int(len(values) * 0.95) - 1], 3) if len(values) >= 2 else round(values[0], 3),
    }


def build_report(arguments, regression, summary, records, peak_values):
    report = {
        "mode": "regression" if regression is not None else ("log" if arguments.log else "launch"),
        "source": str(arguments.log or arguments.binary),
        "system": platform.uname()._asdict(),
        "summary": summary,
        "cold_start_s": summary.get("median_s"),
        "peak_rss_mib": round(max(peak_values), 1) if peak_values else None,
    }
    if regression is not None:
        fixture = regression["config"]["fixture"]
        report["fixture"] = {
            "repository": str(regression["repository"]),
            "ref": fixture["ref"],
            "files": fixture["files"],
            "large_file_lines": fixture["large_file"]["lines"],
        }
        report["operations"] = [operation["name"] for operation in regression["config"]["operations"]]
        report["runs"] = records
    return report


def emit_regression_warnings(report, config):
    """Annotate threshold breaches without changing the process exit status."""
    cold_start = report.get("cold_start_s")
    peak_rss = report.get("peak_rss_mib")
    cold_limit = config["thresholds"]["cold_start_s"]
    rss_limit = config["thresholds"]["peak_rss_mib"]
    if cold_start is not None and cold_start > cold_limit:
        print(f"::warning::Cold-start regression: median {cold_start}s exceeds {cold_limit}s")
    if peak_rss is not None and peak_rss > rss_limit:
        print(f"::warning::Peak RSS regression: {peak_rss} MiB exceeds {rss_limit} MiB")


def write_job_summary(path, report, config):
    """Write the measured metrics as a GitHub job summary."""
    cold_start = report.get("cold_start_s")
    peak_rss = report.get("peak_rss_mib")
    cold_limit = config["thresholds"]["cold_start_s"]
    rss_limit = config["thresholds"]["peak_rss_mib"]
    lines = [
        "## Memory and startup advisory regression",
        "",
        f"- Fixture: `{report['fixture']['ref']}`",
        f"- Operations: {', '.join(report['operations'])}",
        f"- Runs: {len(report['runs'])}",
        "",
        "| Metric | Measured | Warning threshold | Status |",
        "| --- | ---: | ---: | --- |",
        f"| Cold start (median) | {cold_start if cold_start is not None else 'n/a'} s | {cold_limit} s | "
        f"{'warn' if cold_start is not None and cold_start > cold_limit else 'ok'} |",
        f"| Peak RSS | {peak_rss if peak_rss is not None else 'n/a'} MiB | {rss_limit} MiB | "
        f"{'warn' if peak_rss is not None and peak_rss > rss_limit else 'ok'} |",
        "",
        "Thresholds are advisory: exceeding them emits a warning and never fails the job.",
        "",
    ]
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("a", encoding="utf-8") as summary_file:
        summary_file.write("\n".join(lines))


def main():
    parser = argparse.ArgumentParser(
        description="Cold-start benchmark for Wu on Windows (log parse or live launch)."
    )
    parser.add_argument("--log", type=Path, help="Parse an existing WuIDE.log instead of launching")
    parser.add_argument("--binary", type=Path, help="Editor executable to launch (IDE.exe)")
    parser.add_argument("--runs", type=int, default=5, help="Launch count in live mode (default 5)")
    parser.add_argument("--profile-root", type=Path, help="Directory for throwaway profiles (default: temp)")
    parser.add_argument("--output", type=Path, help="Write a JSON report here")
    parser.add_argument("--keep-logs", action="store_true", help="Keep per-run profiles for debugging")
    parser.add_argument("--config", type=Path, help="Advisory regression config (JSON)")
    parser.add_argument("--dry-run", action="store_true", help="Validate the config and print the plan without launching")
    parser.add_argument("--summary", type=Path, help="Append a Markdown report to this file (GITHUB_STEP_SUMMARY)")
    parser.add_argument("--fail-over", type=float, default=5.0,
                        help="Exit nonzero when the median exceeds this many seconds (standalone startup benchmark only)")
    arguments = parser.parse_args()

    if arguments.dry_run:
        if arguments.config is None:
            parser.error("--dry-run requires --config")
        print_regression_plan(load_regression_config(arguments.config), arguments.binary, arguments.runs)
        return

    if bool(arguments.log) == bool(arguments.binary):
        parser.error("Pass exactly one of --log or --binary")

    regression = None
    records = []
    peak_values = []
    if arguments.log:
        if not arguments.log.is_file():
            sys.exit(f"No such log: {arguments.log}")
        history = durations_from_log(arguments.log)
        values = [duration for _, duration in history]
        print(f"Parsed {len(history)} launches from {arguments.log}")
        for timestamp, duration in history[-10:]:
            print(f"  {timestamp}  {duration:6.2f}s")
    else:
        if not arguments.binary.is_file():
            sys.exit(f"Not an executable: {arguments.binary}")
        if arguments.config is not None:
            config = load_regression_config(arguments.config)
            repository = (arguments.config.parent / config["fixture"]["repository"]).resolve()
            if not repository.is_dir():
                sys.exit(f"No such fixture repository: {repository}")
            regression = {"config": config, "repository": repository}
        profile_root = arguments.profile_root or (
            Path(os.environ.get("TEMP", ".")) / "wu-startup-benchmark"
        )
        profile_root.mkdir(parents=True, exist_ok=True)
        print(f"Launching {arguments.binary} ({arguments.runs} runs, profiles in {profile_root})")
        records = measure_launch(
            arguments.binary.resolve(), arguments.runs, profile_root, arguments.keep_logs, regression
        )
        values = [record["startup_seconds"] for record in records if record["first_frame_seconds"] is not None]
        peak_values = [record["peak_rss_mib"] for record in records if record.get("peak_rss_mib") is not None]

    summary = summarize(values)
    if summary:
        print(
            f"median {summary['median_s']}s  "
            f"min {summary['min_s']}s  max {summary['max_s']}s  "
            f"p95 {summary['p95_s']}s  n={summary['runs']}"
        )
    report = build_report(arguments, regression, summary, records, peak_values)
    if arguments.output:
        arguments.output.parent.mkdir(parents=True, exist_ok=True)
        arguments.output.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
        print(f"Report: {arguments.output}")
    if regression is not None:
        if arguments.summary is not None:
            write_job_summary(arguments.summary, report, regression["config"])
        emit_regression_warnings(report, regression["config"])
    elif arguments.summary is not None:
        parser.error("--summary requires --config")
    if regression is None and values and statistics.median(values) > arguments.fail_over:
        sys.exit(
            f"Startup regression: median {statistics.median(values):.2f}s "
            f"exceeds the {arguments.fail_over}s threshold"
        )


if __name__ == "__main__":
    try:
        main()
    except (OSError, RuntimeError, ValueError, tarfile.TarError, subprocess.SubprocessError) as error:
        sys.exit(str(error))
