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

The startup interval is the same pair of log lines the reliability module
emits: "starting wu version ..." and "workspace] Rendered first frame". When
launching directly, a temporary log is captured per run so both lines come
from the measured process only.

Typical usage:

    python script/startup-benchmark-windows.py --log "%LOCALAPPDATA%/WuIDE/logs/WuIDE.log"
    python script/startup-benchmark-windows.py --binary D:/cargo-target/release-fast/IDE.exe --runs 5
"""

import argparse
import datetime
import json
import os
from pathlib import Path
import platform
import re
import shutil
import statistics
import subprocess
import sys
import time

# Logs use ISO timestamps with millisecond precision; keep the fraction so
# sub-second startups do not all collapse to "0s".
LOG_TIME = re.compile(
    r"(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d+)?)(?:\+\d\d:\d\d)?"
)
START_MARK = "starting wu version"
FRAME_MARK = "Rendered first frame"
MAX_STARTUP_SECONDS = 120.0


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
            elif FRAME_MARK in line and starts:
                frame = parse_log_time(line)
                duration = (frame - starts[-1]).total_seconds()
                if 0 <= duration <= MAX_STARTUP_SECONDS:
                    results.append((starts[-1], duration))
                frame = None
                starts.append(None)
    return results


def process_tree_private_bytes(root_id):
    """Sum private bytes over a process and all descendants via PowerShell."""
    script = (
        "$ErrorActionPreference='SilentlyContinue';"
        "$ids=@(%d);"
        "$ids+= (Get-CimInstance Win32_Process | "
        "Where-Object { $_.ParentProcessId -in $ids }).ProcessId;"
        # second pass: grandchildren appeared while we were querying
        "$ids+= (Get-CimInstance Win32_Process | "
        "Where-Object { $_.ParentProcessId -in $ids }).ProcessId;"
        "(Get-Process -Id $ids | Measure-Object -Sum PrivateMemorySize64).Sum"
    ) % root_id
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


def measure_launch(binary, runs, profile_root, keep_logs):
    """Launch the editor against throwaway profiles; return per-run records."""
    records = []
    for run in range(1, runs + 1):
        profile = profile_root / f"run-{run:02d}"
        log_dir = profile / "logs"
        log_dir.mkdir(parents=True, exist_ok=True)
        environment = dict(os.environ)
        environment["WU_DATA_DIR"] = str(profile)
        started = time.perf_counter()
        process = subprocess.Popen(
            [str(binary), f"--user-data-dir={profile}"],
            cwd=str(profile),
            env=environment,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        frame = wait_for_frame(log_dir / "WuIDE.log", time.monotonic() + 90)
        elapsed = time.perf_counter() - started
        memory = process_tree_private_bytes(process.pid)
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
            "private_memory_mib": round(memory / (1024 * 1024), 1) if memory else None,
        }
        records.append(record)
        print(
            f"  run {run}: startup {record['startup_seconds']}s, "
            f"first frame {record['first_frame_seconds']}s, "
            f"private {record['private_memory_mib']} MiB",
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
    parser.add_argument("--fail-over", type=float, default=5.0,
                        help="Exit nonzero when the median exceeds this many seconds (CI gate)")
    arguments = parser.parse_args()

    if bool(arguments.log) == bool(arguments.binary):
        parser.error("Pass exactly one of --log or --binary")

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
        profile_root = arguments.profile_root or (
            Path(os.environ.get("TEMP", ".")) / "wu-startup-benchmark"
        )
        profile_root.mkdir(parents=True, exist_ok=True)
        print(f"Launching {arguments.binary} ({arguments.runs} runs, profiles in {profile_root})")
        records = measure_launch(
            arguments.binary.resolve(), arguments.runs, profile_root, arguments.keep_logs
        )
        values = [record["startup_seconds"] for record in records if record["first_frame_seconds"] is not None]

    summary = summarize(values)
    if summary:
        print(
            f"median {summary['median_s']}s  "
            f"min {summary['min_s']}s  max {summary['max_s']}s  "
            f"p95 {summary['p95_s']}s  n={summary['runs']}"
        )
    if arguments.output:
        report = {
            "mode": "log" if arguments.log else "launch",
            "source": str(arguments.log or arguments.binary),
            "system": platform.uname()._asdict(),
            "summary": summary,
        }
        arguments.output.parent.mkdir(parents=True, exist_ok=True)
        arguments.output.write_text(json.dumps(report, indent=2) + "\n")
        print(f"Report: {arguments.output}")
    if values and statistics.median(values) > arguments.fail_over:
        sys.exit(
            f"Startup regression: median {statistics.median(values):.2f}s "
            f"exceeds the {arguments.fail_over}s threshold"
        )


if __name__ == "__main__":
    try:
        main()
    except (OSError, RuntimeError, subprocess.SubprocessError) as error:
        sys.exit(str(error))
