"""Bounded direct-write calibration for the disposable ext4 fixture."""
from collections import Counter
from dataclasses import dataclass
import argparse
from concurrent.futures import ThreadPoolExecutor
import json
import mmap
import os
from pathlib import Path
import threading
import time


@dataclass(frozen=True)
class Load:
    writers: int
    mib_per_second: int
    pattern: str = "steady"

    def __post_init__(self):
        if self.writers not in (1, 12) or self.mib_per_second not in (8, 16, 32, 64):
            raise ValueError("unsupported calibration setting")
        if self.pattern not in ("steady", "burst") or self.pattern == "burst" and self.mib_per_second != 32:
            raise ValueError("unsupported writer pattern")


def write_budget(setting, seconds, size):
    if not 0 < seconds <= 15 or size != 128 * 1024:
        raise ValueError("invalid calibration budget")
    return int(seconds * setting.mib_per_second * 2**20 // size // setting.writers)


def burst_wait(elapsed):
    # Four seconds at up to 64 MiB/s, followed by four idle seconds.
    phase = (elapsed + 4.0) % 8.0
    return 8.0 - phase if phase >= 4.0 else 0.0


def direct_write(start, stop, file, payload, deadline, setting, index, seconds, progress=None):
    count = 0
    first = last = None
    limit = write_budget(setting, seconds, len(payload))
    interval = len(payload) * setting.writers / (setting.mib_per_second * 2**20)
    if setting.pattern == "burst":
        interval /= 2
    fd = os.open(file, os.O_WRONLY | os.O_DIRECT | os.O_NOFOLLOW)
    try:
        with mmap.mmap(-1, len(payload)) as aligned:
            aligned[:] = payload
            start.wait()
            while count < limit and time.monotonic() < deadline[0] and not stop.is_set():
                issued = time.monotonic()
                if setting.pattern == "burst":
                    idle = burst_wait(issued - (deadline[0] - seconds))
                    if idle:
                        stop.wait(min(idle, max(0.0, deadline[0] - issued)))
                        continue
                if os.pwrite(fd, aligned, index * len(payload)) != len(payload):
                    raise RuntimeError("short direct write")
                os.fdatasync(fd)
                last = time.monotonic()
                if first is None:
                    first = issued
                count += 1
                if progress:
                    progress(index)
                if stop.wait(max(0.0, min(issued + interval, deadline[0]) - last)):
                    break
    finally:
        os.close(fd)
    return count, first, last


class Coverage:
    def __init__(self):
        self.counts = Counter()
        self.longest = Counter()
        self.current = Counter()
        self.elapsed = 0.0

    def observe(self, sample, seconds):
        disk = sample["destination"]
        cpus = sample["logical_cpus"]
        if disk is None or not cpus or any(row["iowait_pct"] is None for row in cpus):
            self.current.clear()
            return
        self.elapsed += seconds
        busy = disk["busy_pct"] > 95
        queue = disk["queue_mean"] > 8 or disk["queue_now"] > 8
        regimes = set()
        if busy:
            regimes.add("busy_and_queue" if queue else "busy_without_queue")
        if queue:
            regimes.add("queue")
            if not busy:
                regimes.add("queue_without_busy")
        iowait = max(row["iowait_pct"] for row in cpus)
        for limit in (50, 70, 75):
            if iowait > limit:
                regimes.add(f"iowait_{limit}_with_block" if busy or queue else f"iowait_{limit}_only")
        self.current = Counter({key: self.current[key] + seconds for key in regimes})
        self.counts.update(regimes)
        for key in regimes:
            self.longest[key] = max(self.longest[key], self.current[key])

    def result(self, regime, seconds, valid, covered):
        measured = min(covered, self.elapsed)
        hit = self.longest[regime]
        return {"windows": dict(self.counts), "longest_observed_s": dict(self.longest),
                "complete_window_s": measured, "target": regime,
                "sufficient": bool(valid and measured >= seconds * 0.8 and hit >= 2.0)}


def auxiliary_writer(fixture, trial_seconds, pause_start):
    with Path(fixture).open("r+b", buffering=0) as stream:
        payload = stream.read(128 * 1024)
        stream.seek(0)
        if stream.write(payload) != len(payload):
            raise RuntimeError("short auxiliary warm-up write")
        os.fdatasync(stream.fileno())
    if len(payload) != 128 * 1024:
        raise RuntimeError("incorrect auxiliary extent")
    cgroup = next(line[3:] for line in Path("/proc/self/cgroup").read_text().splitlines()
                  if line.startswith("0::/"))
    print(json.dumps({"cgroup": cgroup}), flush=True)
    trial_start = float(input())
    start = trial_start + pause_start + 0.8
    duration = 1 if trial_seconds <= 8 else 2
    time.sleep(max(0, start - time.monotonic()))
    launch, stop = threading.Event(), threading.Event()
    launch.set()
    count, first, last = direct_write(launch, stop, Path(fixture), payload, [start + duration],
                                      Load(1, 8), 0, duration)
    time.sleep(max(0, trial_start + trial_seconds - time.monotonic()))
    print(json.dumps({"writes": count, "bytes": count * len(payload),
                      "first": first, "last": last}), flush=True)


def scoped_writer():
    parser = argparse.ArgumentParser()
    parser.add_argument("fixture", type=Path)
    for name in ("writers", "cap", "seconds", "pause_start", "pause_end"):
        parser.add_argument(name, type=int)
    parser.add_argument("--pattern", choices=("steady", "burst"), default="steady")
    args = parser.parse_args()
    setting = Load(args.writers, args.cap, args.pattern)
    with args.fixture.open("rb") as stream:
        payload = stream.read(128 * 1024)
    write_budget(setting, args.seconds, len(payload))
    cgroup = next(line[3:] for line in Path("/proc/self/cgroup").read_text().splitlines()
                  if line.startswith("0::/"))
    print(json.dumps({"cgroup": cgroup}), flush=True)
    start_at = float(input())
    deadline = [start_at + args.seconds]
    start, stop = threading.Event(), threading.Event()
    pause_hits = [None] * setting.writers

    def progress(index):
        now = time.monotonic()
        if start_at + args.pause_start + 0.25 <= now < start_at + args.pause_end - 0.25:
            pause_hits[index] = now

    with ThreadPoolExecutor(max_workers=setting.writers) as pool:
        jobs = [pool.submit(direct_write, start, stop, args.fixture, payload, deadline,
                            setting, index, args.seconds, progress) for index in range(setting.writers)]
        time.sleep(max(0, start_at - time.monotonic()))
        start.set()
        totals = [job.result() for job in jobs]
    print(json.dumps({"totals": totals, "pause_hits": pause_hits}), flush=True)


if __name__ == "__main__":
    import sys

    if sys.argv[1:2] == ["--auxiliary"]:
        auxiliary_writer(sys.argv[2], *map(int, sys.argv[3:]))
    else:
        scoped_writer()
