"""Pause-local pressure qualification on adjacent, identity-bound disk deltas."""
import time
from pressure_coordinated import diskstats, read
from pathlib import Path


# Four Williams rows balance each setting's position and preceding setting.
ORDER = ((0, 1, 3, 2), (1, 2, 0, 3), (2, 3, 1, 0), (3, 0, 2, 1))
ENABLED_FIRST = ((False, True, False, True), (False, False, True, True),
                 (True, False, True, False), (True, True, False, False))
IN_FLIGHT_INDEX = 8
SETTINGS = ((1, "steady"), (1, "burst"), (12, "steady"), (12, "burst"))


def balanced_trials():
    for rotation, row in enumerate(ORDER):
        for position, setting in enumerate(row):
            enabled_first = ENABLED_FIRST[rotation][position]
            yield rotation, position, SETTINGS[setting], (enabled_first, not enabled_first)


class PausePressure:
    def __init__(self, disk):
        self.disk = disk
        self.previous = None
        self.elapsed = self.data_s = 0.0
        self.count = self.gaps = 0
        self.streak_start = {}
        self.longest = {"busy_without_queue": 0.0, "queue": 0.0}
        self.peak_busy = self.peak_queue = 0.0
        self.cpu_ns = 0

    def observe(self, holding):
        if not holding:
            self.previous = None
            self.streak_start.clear()
            return
        cpu = time.thread_time_ns()
        start = time.monotonic()
        counters = read(Path("/proc/diskstats"), diskstats) if self.disk.valid() else None
        row = (counters or {}).get(self.disk.number)
        if row is not None and not self.disk.valid():
            row = None
        end = time.monotonic()
        self.record(start, end, row)
        self.cpu_ns += time.thread_time_ns() - cpu

    def record(self, start, end, row):
        previous = self.previous
        self.previous = (start, end, row) if row is not None and end >= start else None
        if previous is None:
            self.streak_start.clear()
            return
        left, left_end, old = previous
        wall = end - left
        lower = start - left_end
        if self.previous is None or lower <= 0 or wall > 0.20:
            self.gaps += 1
            self.streak_start.clear()
            return
        # Reads, writes, timing, and optional discard/flush fields are cumulative.
        # The in-flight count is a gauge and can legitimately fall.
        if len(row) != len(old) or any(
            current < prior for index, (prior, current) in enumerate(zip(old, row))
            if index != IN_FLIGHT_INDEX
        ):
            self.gaps += 1
            self.streak_start.clear()
            return
        busy_ms, weighted_ms = (row[i] - old[i] for i in (9, 10))
        self.count += 1
        self.data_s += lower
        busy_lower = busy_ms / (wall * 10)
        queue_lower = weighted_ms / (wall * 1000)
        queue_upper = weighted_ms / (lower * 1000)
        self.peak_busy = max(self.peak_busy, busy_lower)
        self.peak_queue = max(self.peak_queue, queue_lower)
        hits = {"busy_without_queue": busy_lower > 95 and queue_upper <= 8 and row[IN_FLIGHT_INDEX] <= 8,
                "queue": queue_lower > 8}
        for regime, hit in hits.items():
            if hit:
                origin = self.streak_start.setdefault(regime, left_end)
                self.longest[regime] = max(self.longest[regime], start - origin)
            else:
                self.streak_start.pop(regime, None)

    def report(self, start, end):
        self.elapsed = end - start if start is not None and end is not None else 0.0
        covered = self.elapsed > 0 and self.data_s >= self.elapsed * 0.90
        return {"device": self.disk.describe(), "pause_s": self.elapsed, "complete_s": self.data_s,
                "sample_count": self.count, "gaps": self.gaps, "coverage_qualified": covered,
                "longest_s": self.longest, "peak_busy_lower_pct": self.peak_busy,
                "peak_queue_lower": self.peak_queue, "cpu_s": self.cpu_ns / 1e9,
                "qualified": {k: covered and v >= 2.0 for k, v in self.longest.items()}}
