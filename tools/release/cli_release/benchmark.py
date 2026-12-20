"""Shared process measurements for release benchmarks.

Run 'python tools/release/bench_hdl.py --help' for an example driver.
Redirect the streams to distinct scratch files. Inspect returncode and
validate outputs for every process, including the unmeasured warm-up.
"""

from __future__ import annotations

import os
from pathlib import Path
import statistics
import subprocess
import sys
import time


def _windows_peak(process):
    import ctypes as c

    class Counters(c.Structure):
        _fields_ = [("size", c.c_ulong), ("faults", c.c_ulong),
                    ("peak", c.c_size_t), ("rest", c.c_size_t * 7)]

    counters = Counters()
    counters.size = c.sizeof(counters)
    # Query the original process handle. Looking up an exited child by PID
    # is unreliable for short commands.
    query = c.WinDLL("kernel32", use_last_error=True).K32GetProcessMemoryInfo
    if not query(c.c_void_p(int(process._handle)), c.byref(counters), counters.size):
        raise c.WinError(c.get_last_error())
    return counters.peak


def _wait(process, timeout):
    if os.name == "nt":
        process.wait(timeout=timeout)
        return _windows_peak(process)

    # wait4 reports this child alone. RUSAGE_CHILDREN would retain the
    # largest reading of *all* previous samples. WNOWAIT keeps the child's
    # PID reserved until we collect its status and memory counters.
    import signal
    import threading

    # Some macOS Python builds omit waitid. Poll only on those builds.
    if not hasattr(os, "waitid"):
        deadline = time.monotonic() + timeout
        while True:
            pid, status, usage = os.wait4(process.pid, os.WNOHANG)
            if pid:
                process.returncode = os.waitstatus_to_exitcode(status)
                return usage.ru_maxrss * (1 if sys.platform == "darwin" else 1024)
            if time.monotonic() >= deadline:
                raise subprocess.TimeoutExpired(process.args, timeout)
            time.sleep(.0005)

    expired = False

    def expire():
        nonlocal expired
        try:
            os.kill(process.pid, signal.SIGKILL)
            expired = True
        except ProcessLookupError:
            pass

    timer = threading.Timer(timeout, expire)
    timer.start()
    try:
        os.waitid(os.P_PID, process.pid, os.WEXITED | os.WNOWAIT)
    finally:
        timer.cancel()
        timer.join()
    _, status, usage = os.wait4(process.pid, 0)
    process.returncode = os.waitstatus_to_exitcode(status)
    if expired and process.returncode == -signal.SIGKILL:
        raise subprocess.TimeoutExpired(process.args, timeout)
    return usage.ru_maxrss * (1 if sys.platform == "darwin" else 1024)


def measure(command, cwd, stdout, stderr, *, timeout=120):
    """Return wall_s, peak_rss_bytes and returncode for a single invocation."""
    if timeout <= 0:
        raise ValueError("timeout must be positive")
    with Path(stdout).open("wb") as output, Path(stderr).open("wb") as errors:
        start = time.perf_counter()
        with subprocess.Popen(command, cwd=cwd, stdin=subprocess.DEVNULL,
                              stdout=output, stderr=errors) as process:
            try:
                peak = _wait(process, timeout)
            except BaseException:
                process.kill()
                raise
            duration = time.perf_counter() - start
    if peak <= 0:
        raise RuntimeError("no process memory reading")
    return dict(wall_s=duration, peak_rss_bytes=peak, returncode=process.returncode)


def trials(repeats):
    """Yield (round, label) in alternating order. Round 0 is the warm-up."""
    if repeats < 5:
        raise ValueError("at least five measured trials are required")
    labels = ("baseline", "candidate")
    for number in range(repeats + 1):
        for label in (labels[::-1] if number % 2 else labels):
            yield number, label


def summarize(samples):
    """Summarize one label and case, after excluding warm-up samples."""
    if len(samples) < 5:
        raise ValueError("missing measurements")
    seconds = [row["wall_s"] for row in samples]
    rss = [row["peak_rss_bytes"] for row in samples]
    return dict(median_s=statistics.median(seconds), min_s=min(seconds),
                max_s=max(seconds), stdev_s=statistics.stdev(seconds),
                peak_rss_bytes=max(rss), median_rss_bytes=statistics.median(rss),
                samples=samples)
