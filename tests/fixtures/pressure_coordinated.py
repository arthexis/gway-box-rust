"""Bounded, opt-in measurement for the disposable pressure fixture."""
from collections import Counter, deque
import os
from pathlib import Path
import re
import subprocess
import sys
import time


def psi(text):
    return {fields[0]: int(next(word[6:] for word in fields if word.startswith("total=")))
            for fields in map(str.split, text.splitlines()) if fields[0] in ("some", "full")}


def swap(text):
    return {name: int(value) * os.sysconf("SC_PAGE_SIZE")
            for name, value in map(str.split, text.splitlines()) if name in ("pswpin", "pswpout")}


def io_stat(text, devices):
    result = {}
    for device, *fields in map(str.split, text.splitlines()):
        if device in devices:
            result[device] = {name: int(value) for name, value in (f.split("=") for f in fields)
                              if name in ("rbytes", "wbytes", "rios", "wios")}
    return result


def read(path, parser):
    try:
        return parser(path.read_text())
    except (OSError, ValueError, StopIteration, IndexError):
        return None


def identity(path):
    try:
        meta = path.stat()
        return meta.st_dev, meta.st_ino
    except OSError:
        return None


def delta(before, after):
    if not before or not after or before.keys() != after.keys():
        return None
    result = {key: after[key] - value for key, value in before.items()}
    return result if min(result.values()) >= 0 else None


def grouped_delta(before, after, groups):
    return {key: delta((before or {}).get(key), (after or {}).get(key)) for key in groups}


def cgroups(units, competitor=None):
    root = Path("/sys/fs/cgroup")
    paths = {}
    own = read(Path("/proc/self/cgroup"),
               lambda text: next(line[3:] for line in text.splitlines() if line.startswith("0::/")))
    if own:
        paths["box"] = root / own.lstrip("/")
    if competitor:
        path = (root / competitor.lstrip("/")).resolve()
        if competitor == "/" or not path.is_relative_to(root) or not identity(path):
            raise ValueError("invalid competitor cgroup")
        paths["competitor"] = path
    if len(units) > 8 or len(set(units)) != len(units):
        raise ValueError("select at most eight distinct services")
    for unit in units:
        if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.@-]*\.service", unit):
            raise ValueError("expected an explicit systemd service name")
        result = subprocess.run(["systemctl", "show", "-p", "ControlGroup", "--value", unit],
                                capture_output=True, text=True, timeout=2, check=True)
        name = result.stdout.strip()
        if not name.startswith("/") or name == "/":
            raise ValueError(f"no service cgroup for {unit}")
        path = (root / name.lstrip("/")).resolve()
        if not path.is_relative_to(root):
            raise ValueError("service cgroup outside cgroup v2")
        paths[unit] = path
    if competitor and "box" not in paths:
        raise ValueError("missing Box cgroup")
    if any(a == b or a in b.parents for i, a in enumerate(paths.values())
           for j, b in enumerate(paths.values()) if i != j):
        raise ValueError("overlapping cgroup selections")
    return {label: (path, identity(path)) for label, path in paths.items()}


class Disk:
    def __init__(self, path):
        dev = path.stat().st_rdev
        self.number = f"{os.major(dev)}:{os.minor(dev)}"
        self.link = Path("/sys/dev/block") / self.number
        self.layer = self.link.resolve(strict=True)
        parent = self.layer.parent if (self.layer / "partition").exists() else self.layer
        self.backing = read(parent / "dev", str.strip) or self.number
        self.seq_path = parent / "diskseq"
        self.seq = read(self.seq_path, int)
        self.sysfs_id = identity(self.layer)

    def valid(self):
        return (self.link.resolve() == self.layer and identity(self.layer) == self.sysfs_id
                and read(self.seq_path, int) == self.seq)

    def describe(self):
        return {"dev": self.number, "layer": self.layer.name, "diskseq": self.seq,
                "parent": self.seq_path.parent.name, "parent_dev": self.backing}


def diskstats(text):
    # Keep the original 11 fields plus optional discard and flush counters.
    return {f"{row[0]}:{row[1]}": tuple(map(int, row[3:20]))
            for row in map(str.split, text.splitlines()) if len(row) >= 14}


def disk_delta(before, after, elapsed):
    if before is None or after is None:
        return None
    read_bytes, written_bytes, busy, weighted = (
        (after[index] - before[index]) * scale
        for index, scale in ((2, 512), (6, 512), (9, 1), (10, 1)))
    if min(read_bytes, written_bytes, busy, weighted) < 0:
        return None
    return {"read_bytes": read_bytes, "written_bytes": written_bytes,
            "busy_pct": busy / (elapsed * 10), "queue_mean": weighted / (elapsed * 1000),
            "in_flight": after[8]}


class Coverage:
    def __init__(self):
        self.seen = Counter()
        self.current = Counter()
        self.longest = Counter()
        self.index = None
        self.phase = None

    def observe(self, index, phase, present):
        if self.index != index - 1 or self.phase != phase:
            self.current.clear()
        self.index, self.phase = index, phase
        for name in present:
            self.seen[phase, name] += 1
            self.current[name] += 1
            key = (phase, name)
            self.longest[key] = max(self.longest[key], self.current[name])
        for name in self.current.keys() - present:
            del self.current[name]

    def report(self, expected, names):
        return {phase: {name: {"expected": count, "seen": self.seen[phase, name],
                              "longest_ticks": self.longest[phase, name],
                              "qualified": count > 0 and self.seen[phase, name] * 10 >= count * 9}
                        for name in names} for phase, count in expected.items()}


class Sampler:
    def __init__(self, devices, groups):
        self.disks = dict(zip(("source", "destination"), map(Disk, devices), strict=True))
        self.groups = groups
        self.numbers = {number for disk in self.disks.values() for number in (disk.number, disk.backing)}
        self.trace = deque(maxlen=180)
        self.cpu_ns = 0
        self.samples = 0

    def snapshot(self):
        cpu = time.thread_time_ns()
        raw = read(Path("/proc/diskstats"), diskstats) or {}
        blocks = {name: raw.get(disk.number) if disk.valid() else None
                  for name, disk in self.disks.items()}
        groups = {}
        for name, (path, original) in self.groups.items():
            counters = read(path / "io.stat", lambda text: io_stat(text, self.numbers))
            groups[name] = counters if original and identity(path) == original else None
        result = (blocks, read(Path("/proc/pressure/io"), psi),
                  read(Path("/proc/vmstat"), swap), groups)
        self.cpu_ns += time.thread_time_ns() - cpu
        return result

    def start(self, when, boundaries):
        self.last = self.snapshot()
        self.start_at = self.last_at = when
        self.next_index = 0
        self.boundaries = boundaries
        self.transitions = []
        self.coverage = Coverage()
        self.expected = Counter({phase: end - start - 1
                                 for (phase, end), start in
                                 zip(boundaries, [0, *(end for _, end in boundaries[:-1])], strict=True)})
        self.trace.clear()
        self.samples = 0

    def interval(self, left, right):
        start = 0
        for phase, end in self.boundaries:
            if start <= left and right <= end:
                return phase
            start = end
        return "mixed"

    def mark(self, now, state):
        self.transitions.append((now - self.start_at, state))

    def tick(self, now):
        offset = now - self.start_at - 0.5
        if offset < 0:
            return
        index = int(offset)
        if index < self.next_index or index >= self.boundaries[-1][1]:
            return
        cpu = time.thread_time_ns()
        prior_cpu = self.cpu_ns
        after = self.snapshot()
        elapsed = now - self.last_at
        planned = self.interval(index - 0.5, index + 0.5)
        phase = self.interval(self.last_at - self.start_at, now - self.start_at)
        if phase != planned:
            phase = "mixed"
        if any(self.last_at - self.start_at < when <= now - self.start_at
               for when, _ in self.transitions):
            phase = "mixed"
        blocks = {key: disk_delta(self.last[0][key], after[0][key], elapsed) for key in self.disks}
        pressure = delta(self.last[1], after[1])
        paging = delta(self.last[2], after[2])
        groups = {key: grouped_delta(self.last[3].get(key), after[3].get(key), self.numbers)
                  for key in self.groups}
        present = {key for key, value in blocks.items() if value is not None}
        if pressure is not None and set(pressure) == {"some", "full"}:
            present.add("psi")
        if paging is not None and set(paging) == {"pswpin", "pswpout"}:
            present.add("swap")
        fields = {"rbytes", "wbytes", "rios", "wios"}
        present.update(f"{key}@{number}" for key, group in groups.items()
                       for number, row in group.items() if row is not None and fields <= row.keys())
        if {*self.disks, "psi", "swap"} <= present:
            present.add("core")
        if index == self.next_index:
            self.coverage.observe(index, phase, present)
        else:
            self.coverage.observe(index, "mixed", set())
            phase = "mixed"
        self.trace.append({"tick": index, "elapsed_s": elapsed, "phase": phase,
                           "block": blocks, "psi_us": pressure, "swap_bytes": paging,
                           "cgroup_io": groups})
        self.last, self.last_at, self.next_index = after, now, index + 1
        self.samples += 1
        self.cpu_ns = prior_cpu + time.thread_time_ns() - cpu

    def report(self):
        # The trace owns only bounded built-in containers. Count each retained object once.
        visited = set()

        def retained(value):
            if id(value) in visited:
                return 0
            visited.add(id(value))
            if isinstance(value, dict):
                values = (*value.keys(), *value.values())
            elif isinstance(value, (list, tuple, deque)):
                values = value
            else:
                values = ()
            return sys.getsizeof(value) + sum(map(retained, values))

        core = (*self.disks, "psi", "swap", "core")
        accounting = tuple(f"{group}@{number}" for group in self.groups for number in sorted(self.numbers))
        coverage = self.coverage.report(self.expected, (*core, *accounting))
        qualified = all(row["core"]["qualified"] for row in coverage.values())
        accounting_qualified = bool(accounting) and all(
            row[name]["qualified"] for row in coverage.values() for name in accounting)
        return {"devices": {name: disk.describe() for name, disk in self.disks.items()},
                "cgroups": {name: {"path": str(path), "identity": original}
                            for name, (path, original) in self.groups.items()},
                "transitions": self.transitions,
                "shared_backing": len({disk.backing for disk in self.disks.values()}) < len(self.disks),
                "coverage": coverage, "core_qualified": qualified,
                "full_qualified": qualified and accounting_qualified,
                "accounting": "observed layers only; unobserved activity is unattributed",
                "sampled_ticks": self.samples, "trace_dropped": self.samples - len(self.trace),
                "sampler_cpu_s": self.cpu_ns / 1e9,
                "retained_trace_bytes": retained(self.trace),
                "windows": list(self.trace)}
