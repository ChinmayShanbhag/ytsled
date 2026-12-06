#!/usr/bin/env python3
"""Measure ytsled and equivalent local workloads on deterministic fixtures."""

import argparse
from contextlib import closing
from dataclasses import dataclass
import html
import json
import os
from pathlib import Path
import platform
import re
import sqlite3
import statistics
import string
import subprocess
import sys
import tempfile
import time


ARCHIVE_IDS = 10_000
VTT_FILES = 5_000
MIB = 1024 ** 2
PHRASES = (
    ("Today we will review the project settings", "Start with the audio &amp; video panel"),
    ("Keep the timeline open while you work", "That makes it easier to see the next cut"),
    ("Use the preview to check the framing", "Then save a copy before changing anything"),
    ("Look for the marker on the right", "It shows where the second segment begins"),
    ("The first example uses a short recording", "You can follow along without extra files"),
    ("This section covers the final export", "Choose the format that fits your workflow"),
)
MARKUP = re.compile(r"<[^<>]+>")
PUNCTUATION = ".?!,:;。？！，"


@dataclass(frozen=True)
class Measurement:
    seconds: float
    peak_bytes: int
    output: str


def timestamp(milliseconds):
    seconds, fraction = divmod(milliseconds, 1000)
    minutes, seconds = divmod(seconds, 60)
    hours, minutes = divmod(minutes, 60)
    return f"{hours:02}:{minutes:02}:{seconds:02}.{fraction:03}"


def generate_fixtures(root):
    archive = root / "archive.txt"
    archive.write_text(
        "".join(f"youtube clip-{index:05}\n" for index in range(ARCHIVE_IDS)),
        encoding="utf-8",
    )
    queries = root / "queries.txt"
    queries.write_text(
        "".join(
            f"clip-{2 * index:05}\nclip-{ARCHIVE_IDS + index:05}\n"
            for index in range(ARCHIVE_IDS // 2)
        ),
        encoding="utf-8",
    )

    captions = root / "captions"
    captions.mkdir()
    for index in range(VTT_FILES):
        blocks = ["WEBVTT\nKind: captions\nLanguage: en"]
        for section in range(16):
            before, after = PHRASES[(index + section) % len(PHRASES)]
            start = 8_000 * section
            blocks.extend(
                (
                    f"{timestamp(start)} --> {timestamp(start + 2250)} align:start\n"
                    f"{before}",
                    f"{timestamp(start + 2250)} --> {timestamp(start + 5125)} align:start\n"
                    f"{before}.\n<{timestamp(start + 2500)}><c>{after}</c>",
                    f"{timestamp(start + 5125)} --> {timestamp(start + 7000)}\n"
                    f"<c>{after}</c>",
                )
            )
        (captions / f"clip-{index:05}.vtt").write_text("\n\n".join(blocks) + "\n", encoding="utf-8")
    return archive, queries, captions


def scan_archive(archive, queries):
    wanted = set(queries.read_text(encoding="utf-8").splitlines())
    total = len(wanted)
    with archive.open(encoding="utf-8") as lines:
        for line in lines:
            video_id = line.split(maxsplit=1)[1].strip()
            wanted.discard(video_id)
    print(total - len(wanted))


def lookup_sqlite(archive, queries):
    wanted = queries.read_text(encoding="utf-8").splitlines()
    matches = 0
    with closing(sqlite3.connect(archive.as_uri() + "?mode=ro", uri=True)) as db:
        for offset in range(0, len(wanted), 500):
            batch = wanted[offset : offset + 500]
            parameters = ",".join("?" for _ in batch)
            matches += db.execute(
                f"SELECT count(*) FROM videos WHERE status = 'completed' AND id IN ({parameters})",
                batch,
            ).fetchone()[0]
    print(matches)


def seconds(clock):
    hours, minutes, fractional = clock.split(":")
    return 3600 * int(hours) + 60 * int(minutes) + float(fractional)


def comparison_word(word):
    return (word.strip(string.punctuation + PUNCTUATION) or word).lower()


def clean_vtt(path):
    """Parse and deduplicate the WebVTT cues used in this benchmark."""
    segments = []
    previous = []
    previous_start = previous_end = 0.0
    for block in path.read_text(encoding="utf-8").strip().split("\n\n")[1:]:
        timing, *lines = block.splitlines()
        begin, _, end, *_ = timing.split()
        start, stop = seconds(begin), seconds(end)
        words = html.unescape(MARKUP.sub("", " ".join(lines))).split()
        normalized = [comparison_word(word) for word in words]
        repeated = 0
        if previous_start <= start <= previous_end + 0.001:
            repeated = next(
                (
                    count
                    for count in range(min(len(previous), len(words)), 0, -1)
                    if previous[-count:] == normalized[:count]
                ),
                0,
            )
        if repeated:
            punctuation = words[repeated - 1][-1]
            if punctuation in PUNCTUATION and segments[-1]["text"][-1] not in PUNCTUATION:
                segments[-1]["text"] += punctuation
        if repeated == len(words):
            segments[-1]["end"] = max(segments[-1]["end"], stop)
            previous_end = max(previous_end, stop)
        else:
            segments.append({"start": start, "end": stop, "text": " ".join(words[repeated:]), "chapter_title": None})
            previous = normalized
            previous_start, previous_end = start, stop
    return {
        "video_id": path.stem,
        "title": path.stem,
        "language": "und",
        "text": " ".join(segment["text"] for segment in segments),
        "segments": segments,
    }


def clean_with_python(captions, output):
    with output.open("w", encoding="utf-8", newline="\n") as dataset:
        for path in sorted(captions.glob("*.vtt")):
            dataset.write(json.dumps(clean_vtt(path), ensure_ascii=False, separators=(",", ":")))
            dataset.write("\n")
        dataset.flush()
        os.fsync(dataset.fileno())


def windows_peak_working_set(pid):
    import ctypes
    from ctypes import wintypes

    class Counters(ctypes.Structure):
        _fields_ = [
            ("cb", wintypes.DWORD),
            ("page_fault_count", wintypes.DWORD),
            ("peak_working_set", ctypes.c_size_t),
            ("remaining_counters", ctypes.c_size_t * 7),
        ]

    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
    kernel.OpenProcess.restype = wintypes.HANDLE
    kernel.CloseHandle.argtypes = [wintypes.HANDLE]
    kernel.CloseHandle.restype = wintypes.BOOL
    memory_info = kernel.K32GetProcessMemoryInfo
    memory_info.argtypes = [wintypes.HANDLE, ctypes.POINTER(Counters), wintypes.DWORD]
    memory_info.restype = wintypes.BOOL
    # Popen retains its process handle after wait(), so the exit counters remain available.
    process = kernel.OpenProcess(0x1000, False, pid)  # PROCESS_QUERY_LIMITED_INFORMATION
    if not process:
        raise ctypes.WinError(ctypes.get_last_error())
    try:
        counters = Counters(ctypes.sizeof(Counters))
        if not memory_info(process, ctypes.byref(counters), counters.cb):
            raise ctypes.WinError(ctypes.get_last_error())
        return counters.peak_working_set
    finally:
        kernel.CloseHandle(process)


def measure(command):
    with tempfile.TemporaryFile(mode="w+", encoding="utf-8", errors="replace") as output:
        started = time.perf_counter()
        with subprocess.Popen(command, stdout=output, stderr=subprocess.STDOUT) as process:
            if os.name == "nt":
                process.wait()
                elapsed = time.perf_counter() - started
                peak_bytes = windows_peak_working_set(process.pid)
            else:
                _, status, usage = os.wait4(process.pid, 0)
                elapsed = time.perf_counter() - started
                process.returncode = os.waitstatus_to_exitcode(status)
                peak_bytes = usage.ru_maxrss if sys.platform == "darwin" else usage.ru_maxrss * 1024
        output.seek(0)
        captured = output.read()
        if process.returncode:
            raise RuntimeError(f"{command} exited with {process.returncode}\n{captured}")
        if not peak_bytes:
            raise RuntimeError(f"Peak memory was unavailable for {command}")
    return Measurement(elapsed, peak_bytes, captured.strip())


def verify_datasets(rust_path, python_path):
    count = 0
    with rust_path.open(encoding="utf-8") as rust, python_path.open(encoding="utf-8") as baseline:
        for count, (actual, expected) in enumerate(zip(rust, baseline, strict=True), start=1):
            if json.loads(actual) != json.loads(expected):
                raise RuntimeError(f"Transcript outputs differ at record {count}")
    if count != VTT_FILES:
        raise RuntimeError(f"Expected {VTT_FILES} records, found {count}")


def run_trial(binary, root, fixtures, index):
    archive, queries, captions = fixtures
    root.mkdir()
    database = root / "ytsled.db"
    python = [sys.executable, str(Path(__file__).resolve()), "--worker"]
    text_scan = measure([*python, "scan", archive, queries])
    archive_import = measure([binary, "--database", database, "import-archive", archive])
    sqlite_lookup = measure([*python, "lookup", database, queries])
    if (int(text_scan.output), int(sqlite_lookup.output)) != (ARCHIVE_IDS // 2,) * 2:
        raise RuntimeError("Archive lookups failed to find the expected 5,000 matching IDs")

    rust_output = root / "rust"
    python_output = root / "python.jsonl"
    rust_command = [binary, "--database", root / "subtitles.db", "clean-subs", captions,
                    "--output", rust_output, "--format", "jsonl"]
    python_command = [*python, "clean", captions, python_output]
    # Alternate the order so neither cleaner always reads the input second.
    if index % 2 == 0:
        rust_clean, python_clean = measure(rust_command), measure(python_command)
    else:
        python_clean, rust_clean = measure(python_command), measure(rust_command)
    verify_datasets(rust_output / "transcripts.jsonl", python_output)
    return text_scan, archive_import, sqlite_lookup, python_clean, rust_clean


def print_results(version, trials):
    scans, imports, lookups, python_runs, rust_runs = zip(*trials)
    scan_time, import_time, lookup_time, python_time, rust_time = (
        statistics.median(run.seconds for run in runs)
        for runs in (scans, imports, lookups, python_runs, rust_runs)
    )
    combined_time = statistics.median(
        imported.seconds + checked.seconds for imported, checked in zip(imports, lookups)
    )
    archive_peak = max(run.peak_bytes for run in (*imports, *lookups)) / MIB
    scan_peak, python_peak, rust_peak = (
        max(run.peak_bytes for run in runs) / MIB for runs in (scans, python_runs, rust_runs)
    )
    rows = (
        ("One-time import of 10,000 archive IDs", "-", f"{import_time:.3f} s"),
        ("Lookup time for 10,000 archive IDs", f"{scan_time:.3f} s", f"{lookup_time:.3f} s"),
        ("Import and lookup time", f"{scan_time:.3f} s", f"{combined_time:.3f} s"),
        ("Peak RAM for archive workload", f"{scan_peak:.2f} MiB", f"{archive_peak:.2f} MiB"),
        ("Subtitle cleaning time for 5,000 VTT files", f"{python_time:.3f} s", f"{rust_time:.3f} s"),
        (
            "Subtitle cleaning speed",
            f"{VTT_FILES / python_time:,.0f} files/s",
            f"{VTT_FILES / rust_time:,.0f} files/s",
        ),
        ("Peak RAM for subtitle cleaning", f"{python_peak:.2f} MiB", f"{rust_peak:.2f} MiB"),
    )
    print(
        f"Measured on {platform.system()} {platform.release()} {platform.machine()} "
        f"with {os.cpu_count()} logical CPUs, Python {platform.python_version()}, and {version}."
    )
    print(f"Median wall time including process startup and maximum peak RAM across {len(trials)} run(s).\n")
    print("| Workload | yt-dlp / Python baseline | ytsled |")
    print("| --- | ---: | ---: |")
    for label, baseline, ytsled in rows:
        print(f"| {label} | {baseline} | {ytsled} |")


def main():
    if len(sys.argv) > 1 and sys.argv[1] == "--worker":
        task = {"scan": scan_archive, "lookup": lookup_sqlite, "clean": clean_with_python}
        task[sys.argv[2]](*(Path(value) for value in sys.argv[3:]))
        return

    parser = argparse.ArgumentParser(description=__doc__)
    executable = "ytsled.exe" if os.name == "nt" else "ytsled"
    default_binary = Path(__file__).resolve().parents[1] / "target" / "release" / executable
    parser.add_argument("--binary", type=Path, default=default_binary, help="path to a ytsled release binary")
    parser.add_argument("--repeats", type=int, default=3, help="number of complete trials (default: 3)")
    options = parser.parse_args()
    if options.repeats < 1:
        parser.error("--repeats must be at least one")
    binary = options.binary.resolve()
    if not binary.is_file():
        parser.error(f"binary not found at {binary}; run cargo build --release --locked or set --binary")
    version = subprocess.check_output([binary, "--version"], text=True, encoding="utf-8").strip()

    with tempfile.TemporaryDirectory(prefix="ytsled-bench-") as temporary:
        root = Path(temporary)
        fixtures = generate_fixtures(root)
        trials = [
            run_trial(binary, root / f"trial-{index}", fixtures, index)
            for index in range(options.repeats)
        ]
    print_results(version, trials)


if __name__ == "__main__":
    main()
