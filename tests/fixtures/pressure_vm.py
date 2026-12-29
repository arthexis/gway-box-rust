"""Bounded policy trials with real IO and CPU contention in a disposable VM."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
import hashlib
import json
import math
import os
from pathlib import Path
import random
import re
import subprocess
import sys
import tempfile
import threading
import time
from collections import Counter

from image_layout import compose, identity, run
from loop_close import attached_image, wait_partitions

SEED = 47841
CHUNK = 64 * 1024
PAYLOAD_BYTES = 2 * 1024 * 1024
POLICIES = ("reference", "stop50", "stop70", "stop75", "hysteresis", "adaptive")
WINDOW_MS = 100
LOAD_SECONDS = 1.6
MAX_SECONDS = 12


def sample(box, devices):
    data = run(box, "pressure-sample", "--window-ms", str(WINDOW_MS),
               "--source", devices[0], "--destination", devices[1], "--psi")
    return json.loads(data)


def block_totals(devices, sequence):
    values = {}
    for role, device in zip(("source", "destination"), devices, strict=True):
        meta = device.stat()
        link = Path(f"/sys/dev/block/{os.major(meta.st_rdev)}:{os.minor(meta.st_rdev)}")
        counters = link.resolve(strict=True)
        parent = counters.parent
        fields = (counters / "stat").read_text().split()
        if int((parent / "diskseq").read_text()) != sequence:
            raise RuntimeError("block attachment changed during trial")
        values[role] = (int(fields[2]) * 512, int(fields[6]) * 512)
    return values


def block_delta(before, after):
    result = {}
    for role, (read, written) in before.items():
        end_read, end_written = after[role]
        if end_read < read or end_written < written:
            raise RuntimeError("block counters regressed")
        result[role] = {"read_bytes": end_read - read, "written_bytes": end_written - written}
    return result


class Pacing:
    def __init__(self, policy):
        self.policy = policy
        self.threshold = int(policy[4:]) if policy.startswith("stop") else 50
        self.quiet = 0
        self.budget = 8

    def permit(self, observation):
        group = next(item for item in observation["comparisons"]
                     if item["limits"]["iowait_pct"] == self.threshold)
        reasons = group["coincident_reasons"]
        if self.policy == "reference":
            return 8
        # Missing CPU or block evidence cannot clear a guarded window.
        complete = all(row["iowait_pct"] is not None for row in observation["logical_cpus"])
        complete = complete and all(observation[role] is not None for role in ("source", "destination"))
        if reasons or not complete:
            soft = complete and reasons and all(
                reason["metric"] == "iowait_pct" and reason["measured"] <= 75
                for reason in reasons
            )
            if self.policy == "adaptive" and self.quiet == 0 and soft:
                self.budget = max(1, self.budget // 2)
                return self.budget
            if self.policy in ("hysteresis", "adaptive"):
                self.quiet = 2
                if self.policy == "adaptive":
                    self.budget = 1
            return 0
        if self.quiet:
            self.quiet -= 1
            if self.quiet:
                return 0
        permit = self.budget
        self.budget = min(8, self.budget + 1)
        return permit


def cpu_load(start, stop, payload, cpu):
    os.sched_setaffinity(0, {cpu})
    start.wait()
    until = time.monotonic() + LOAD_SECONDS
    hashes = 0
    while time.monotonic() < until and not stop.is_set():
        hashlib.sha256(payload).digest()
        hashes += 1
    return hashes


def block_load(start, stop, file, payload):
    writes = 0
    # Preallocated before the measurement. Repeated data syncs contend on ext4.
    with file.open("r+b", buffering=0) as stream:
        start.wait()
        until = time.monotonic() + LOAD_SECONDS
        while time.monotonic() < until and not stop.is_set():
            stream.seek((writes % 8) * len(payload))
            stream.write(payload)
            os.fdatasync(stream.fileno())
            writes += 1
            stop.wait(0.01)
    return writes


def service(start, stop, file, cpu):
    os.sched_setaffinity(0, {cpu})
    latency = []
    with file.open("rb", buffering=0) as stream:
        start.wait()
        next_at = time.monotonic()
        while not stop.is_set():
            if stop.wait(max(0, next_at - time.monotonic())):
                break
            stream.seek(0)
            if len(stream.read(4096)) != 4096:
                raise RuntimeError("short reference-service read")
            latency.append((time.monotonic() - next_at) * 1000)
            next_at += 0.02
    return latency


def percentile(values, fraction):
    if not values:
        return None
    return sorted(values)[math.ceil(fraction * len(values)) - 1]


def update_peaks(peaks, observation):
    def keep(metric, value):
        if value is not None:
            peaks[metric] = max(peaks.get(metric, value), value)

    for cpu in observation["logical_cpus"]:
        keep("logical_iowait_pct", cpu["iowait_pct"])
        keep("logical_busy_pct", cpu["busy_pct"])
    for role in ("source", "destination"):
        disk = observation[role]
        if disk is not None:
            for metric in ("busy_pct", "queue_mean", "queue_now"):
                keep(f"{role}_{metric}", disk[metric])
    if observation["io_psi"] is not None:
        keep("io_psi_some_stall_pct", observation["io_psi"]["some_stall_pct"])
        keep("io_psi_full_stall_pct", observation["io_psi"]["full_stall_pct"])


def trial(box, devices, sequence, source, destination, expected, payload, policy):
    target = destination / "output"
    stress = destination / "stress"
    probe = destination / "probe"
    for path, contents in ((stress, payload * 8), (probe, payload[:4096])):
        with path.open("wb") as file:
            file.write(contents)
            file.flush()
            os.fdatasync(file.fileno())

    pacer = Pacing(policy)
    observations = {str(n): Counter() for n in (50, 70, 75)}
    peaks = {}
    copied = paused = windows = 0
    starts = threading.Event()
    stop = threading.Event()
    cpu = min(os.sched_getaffinity(0))
    with ThreadPoolExecutor(max_workers=3) as pool:
        cpu_worker = pool.submit(cpu_load, starts, stop, payload, cpu)
        block_worker = pool.submit(block_load, starts, stop, stress, payload)
        service_worker = pool.submit(service, starts, stop, probe, cpu)
        with source.open("rb", buffering=0) as reader, target.open("xb") as writer:
            try:
                os.posix_fadvise(reader.fileno(), 0, 0, os.POSIX_FADV_DONTNEED)
                before = block_totals(devices, sequence)
                start = time.monotonic()
                starts.set()
                while copied < PAYLOAD_BYTES and time.monotonic()-start < MAX_SECONDS:
                    observation = sample(box, devices)
                    update_peaks(peaks, observation)
                    for group in observation["comparisons"]:
                        key = str(group["limits"]["iowait_pct"])
                        reasons = sorted({f"{r['resource']}:{r['metric']}" for r in group["coincident_reasons"]})
                        observations[key]["+".join(reasons) or "clear"] += 1
                    budget = pacer.permit(observation)
                    windows += 1
                    paused += int(budget == 0)
                    data = reader.read(budget * CHUNK) if budget else b""
                    writer.write(data)
                    copied += len(data)
                writer.flush()
                os.fdatasync(writer.fileno())
                elapsed = time.monotonic() - start
            finally:
                stop.set()
                starts.set()
        cpu_cycles = cpu_worker.result()
        block_writes = block_worker.result()
        latencies = service_worker.result()

    counters = block_delta(before, block_totals(devices, sequence))
    with target.open("rb") as f:
        sha = hashlib.file_digest(f, "sha256").hexdigest()
    with source.open("rb") as f:
        valid_prefix = hashlib.sha256(f.read(copied)).hexdigest()
    if sha != valid_prefix or (copied == PAYLOAD_BYTES and sha != expected):
        raise RuntimeError("copied data failed integrity check")
    for path in (target, stress, probe):
        path.unlink()
    return {
        "policy": policy, "seed": SEED, "complete": copied == PAYLOAD_BYTES,
        "useful_bytes": copied, "block_bytes": counters, "copy_sync_seconds": elapsed,
        "useful_mib_per_second": copied / 2**20 / elapsed, "sha256": sha,
        "cpu_hashes": cpu_cycles, "competing_writes": block_writes,
        "probe_count": len(latencies), "probe_p50_ms": percentile(latencies, 0.5),
        "probe_p95_ms": percentile(latencies, 0.95),
        "observed_peaks": peaks, "sample_windows": windows, "paused_windows": paused, "reason_sets": observations,
    }


def benchmark(box, image, directory):
    expected_image = identity(image)
    node = run("losetup", "--find", "--show", "--partscan", image).decode().strip()
    if not re.fullmatch(r"/dev/loop[0-9]+", node):
        raise RuntimeError("unexpected loop device")
    sysfs = Path("/sys/devices/virtual/block") / Path(node).name
    attached_image(sysfs, image, expected_image)
    sequence = int((sysfs / "diskseq").read_text())
    try:
        wait_partitions(node)
        devices = [Path(f"{node}p{n}") for n in (1, 2)]
        source_mount, target_mount = directory / "source", directory / "target"
        with ExitStack() as mounts:
            for device, point, kind in zip(devices, (source_mount,target_mount), ("vfat","ext4"), strict=True):
                point.mkdir()
                run("mount", "-t", kind, "-o", "nodev,nosuid,noexec", device, point)
                mounts.callback(run, "umount", point)
            rng = random.Random(SEED)
            payload = rng.randbytes(PAYLOAD_BYTES)
            source = source_mount / "data.bin"
            with source.open("xb") as file:
                file.write(payload)
                file.flush()
                os.fdatasync(file.fileno())
            expected = hashlib.sha256(payload).hexdigest()
            policies = list(POLICIES)
            rng.shuffle(policies)
            print(json.dumps({"seed": SEED, "order": policies, "expected_sha256": expected}), flush=True)
            for policy in policies:
                outcome = trial(box,devices,sequence,source,target_mount,expected,payload[:128*1024],policy)
                print(json.dumps(outcome,sort_keys=True),flush=True)
                if policy == "reference" and (
                    not outcome["complete"] or outcome["competing_writes"] == 0
                    or outcome["cpu_hashes"] == 0 or outcome["probe_count"] == 0
                    or outcome["block_bytes"]["destination"]["written_bytes"] == 0
                ):
                    raise RuntimeError("reference trial did not exercise all workload paths")
    finally:
        if int((sysfs / "diskseq").read_text()) != sequence:
            raise RuntimeError("refusing to detach a different loop attachment")
        attached_image(sysfs,image,expected_image)
        run("losetup","--detach",node)


def main():
    if os.geteuid() != 0 or int(os.environ["BOX_TEST_PARENT_MNT"]) == os.stat("/proc/self/ns/mnt").st_ino:
        raise RuntimeError("run only in a disposable private mount namespace")
    box = Path(sys.argv[1]).resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="box-pressure-vm-") as scratch:
        directory = Path(scratch).resolve()
        compose(directory)
        benchmark(box,directory / "candidate.img",directory)


if __name__ == "__main__":
    main()
