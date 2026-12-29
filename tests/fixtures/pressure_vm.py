"""Bounded policy trials with real IO and CPU contention in a disposable VM."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, contextmanager, nullcontext
import hashlib
import json
import math
import os
from pathlib import Path
import random
import re
import resource
import select
import subprocess
import uuid
import sys
import tempfile
import threading
import time
from collections import Counter

from image_layout import compose, identity, run
from loop_close import attached_image, wait_partitions
from pressure_coordinated import Disk, Sampler, cgroups
from pressure_depth import PausePressure, balanced_trials
from pressure_load import Coverage, Load, direct_write, write_budget
from pressure_campaign import CONTROL, POLICIES, REPETITIONS, summarize, trial_order, validate_row

SEED = 47841
CHUNK = 64 * 1024
PAYLOAD_BYTES = 2 * 1024 * 1024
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


def cpu_load(start, stop, payload, cpu, deadline):
    os.sched_setaffinity(0, {cpu})
    start.wait()
    started = time.monotonic()
    hashes = 0
    while time.monotonic() < deadline[0] and not stop.is_set():
        hashlib.sha256(payload).digest()
        hashes += 1
    return hashes, time.monotonic() - started


def block_load(start, stop, file, payload, deadline):
    writes = 0
    # Preallocated before the measurement. Repeated data syncs contend on ext4.
    with file.open("r+b", buffering=0) as stream:
        start.wait()
        started = last = time.monotonic()
        while time.monotonic() < deadline[0] and not stop.is_set():
            stream.seek((writes % 8) * len(payload))
            if stream.write(payload) != len(payload):
                raise RuntimeError("short competing write")
            os.fdatasync(stream.fileno())
            writes += 1
            last = time.monotonic()
            stop.wait(0.01)
    return writes, last - started


def service(start, stop, file, cpu, deadline):
    os.sched_setaffinity(0, {cpu})
    latency = []
    with file.open("rb", buffering=0) as stream:
        start.wait()
        started = last = next_at = time.monotonic()
        while next_at < deadline[0] and not stop.is_set():
            if stop.wait(max(0, next_at - time.monotonic())):
                break
            stream.seek(0)
            if len(stream.read(4096)) != 4096:
                raise RuntimeError("short reference-service read")
            last = time.monotonic()
            latency.append((last - next_at) * 1000)
            next_at += 0.02
    return latency, last - started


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


def child_cpu_seconds():
    usage = resource.getrusage(resource.RUSAGE_CHILDREN)
    return usage.ru_utime + usage.ru_stime


def verify_epoch(writer, expected):
    writer.flush()
    os.fdatasync(writer.fileno())
    writer.seek(0)
    if hashlib.file_digest(writer, "sha256").hexdigest() != expected:
        raise RuntimeError("completed copy epoch failed integrity check")
    writer.seek(0)
    writer.truncate()


@contextmanager
def fixture_process(unit, flags, args):
    command = ["systemd-run", "--quiet", "--collect", f"--unit={unit}", *flags, *args]
    with subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as process:
        try:
            if not select.select([process.stdout], [], [], 10)[0]:
                raise RuntimeError(f"{unit} did not start")
            path = json.loads(process.stdout.readline())["cgroup"]
            if Path(path).name != unit:
                raise RuntimeError(f"{unit} started in a different cgroup")
            yield process, path
        finally:
            if process.poll() is None:
                subprocess.run(["systemctl", "stop", unit], check=False, timeout=10)
                if process.poll() is None:
                    process.kill()


def writer_command(*arguments):
    return [sys.executable, "-B", "-I", str(Path(__file__).with_name("pressure_load.py")),
            *map(str, arguments)]


def writer_scope(stress, load, seconds, pause):
    unit = f"box-pressure-writer-{uuid.uuid4().hex}.scope"
    return fixture_process(unit, ["--scope"],
                           writer_command(stress, load.writers, load.mib_per_second, seconds, *pause,
                                          "--pattern", load.pattern))


def auxiliary_service(fixture, seconds, pause_start):
    unit = f"box-pressure-auxiliary-{uuid.uuid4().hex}.service"
    return fixture_process(unit, ["--pipe", "--wait", "--property=IOAccounting=yes"],
                           ["nsenter", f"--mount=/proc/{os.getpid()}/ns/mnt", "--",
                            *writer_command("--auxiliary", fixture, seconds, pause_start)])


def send_start(process, when):
    process.stdin.write(f"{when}\n")
    process.stdin.close()


def read_outcome(process):
    process.wait(timeout=10)
    if process.returncode:
        raise RuntimeError("fixture writer failed")
    return json.loads(process.stdout.readline())


def attribute_auxiliary(report, unit, evidence):
    device = report["devices"]["destination"]
    layers = {device["dev"], device["parent_dev"]}
    def covered_wbytes(phase, layer):
        expected = report["coverage"][phase]["core"]["expected"]
        deltas = []
        for window in report["windows"]:
            if window["phase"] != phase:
                continue
            row = window["cgroup_io"].get(unit, {}).get(layer)
            if row is not None and row.get("wbytes") is not None:
                deltas.append(row["wbytes"])
        if expected > 0 and len(deltas) == expected:
            return sum(deltas)
        return None

    before = {layer: covered_wbytes("copy_before", layer) for layer in layers}
    during = {layer: covered_wbytes("pause", layer) for layer in layers}
    matched = sorted(layer for layer in layers
                     if before[layer] == 0 and during[layer] is not None
                     and 0 < evidence["bytes"] <= during[layer])
    return {"unit": unit, "known_payload_bytes": evidence["bytes"],
            "before_wbytes_by_layer": before, "pause_wbytes_by_layer": during,
            "matched_layers": matched, "qualified": bool(matched)}


def emit_report(report):
    begin = time.monotonic_ns()
    cpu = time.thread_time_ns()
    output = json.dumps(report, sort_keys=True)
    encode_ns = time.monotonic_ns() - begin
    emit_start = time.monotonic_ns()
    print(output, flush=True)
    print(json.dumps({"emission": {"encoding_wall_ns": encode_ns,
                                  "encode_and_emit_cpu_ns": time.thread_time_ns() - cpu,
                                  "flush_wall_ns": time.monotonic_ns() - emit_start,
                                  "report_bytes": len(output.encode()) + 1}}), file=sys.stderr, flush=True)


def trial(box, devices, sequence, source, destination, expected, payload, policy, seconds, load=None,
          coordinated=False, measure=False, units=(), pause=(5, 9), auxiliary=False, depth=False):
    target = destination / "output"
    stress = destination / "stress"
    probe = destination / "probe"
    aux_file = destination / "auxiliary"
    fixtures = [(stress, payload * (load.writers if load else 8)), (probe, payload[:4096])]
    if auxiliary:
        fixtures.append((aux_file, payload))
    for path, contents in fixtures:
        with path.open("wb") as file:
            file.write(contents)
            file.flush()
            os.fdatasync(file.fileno())

    telemetry = policy != CONTROL
    pacer = Pacing(policy) if telemetry else None
    observations = {str(n): Counter() for n in (50, 70, 75)}
    peaks = {}
    calibration = Coverage() if load else None
    pause_start = pause_end = last_pressure = None
    pause_pressure = Coverage() if coordinated else None
    pause_observed = 0.0
    epochs_at_resume = None
    tracker = PausePressure(Disk(devices[1])) if depth else None
    if tracker and tracker.disk.seq != sequence:
        raise RuntimeError("pressure measurement requires the expected loop diskseq")
    writer_pause = []
    sampler = None
    copied = offset = epochs = paused = windows = 0
    telemetry_wall = telemetry_window = covered_window = verification = 0.0
    sampled = 0
    peak_staging = 0
    deadline = [0.0]
    starts = threading.Event()
    stop = threading.Event()
    cpu = min(os.sched_getaffinity(0))
    scope = writer_scope(stress, load, seconds, pause) if coordinated else nullcontext()
    aux_scope = auxiliary_service(aux_file, seconds, pause[0]) if auxiliary else nullcontext()
    with scope as competitor, aux_scope as aux, ThreadPoolExecutor(
        max_workers=2 + (load.writers if load else 1)
    ) as pool:
        aux_unit = Path(aux[1]).name if aux else None
        observed_units = (*units, aux_unit) if aux else units
        groups = cgroups(observed_units, competitor[1]) if coordinated else {}
        if aux and (str(groups[aux_unit][0]) != f"/sys/fs/cgroup{aux[1]}" or not groups[aux_unit][1]):
            raise RuntimeError("auxiliary cgroup identity changed")
        if measure:
            sampler = Sampler(devices, groups)
        cpu_worker = pool.submit(cpu_load, starts, stop, payload, cpu, deadline)
        if coordinated:
            # The scope owns the competing writes; the Box pool only runs the CPU and latency probes.
            pass
        elif load:
            writers = [pool.submit(direct_write, starts, stop, stress, payload, deadline, load, index, seconds)
                       for index in range(load.writers)]
        else:
            block_worker = pool.submit(block_load, starts, stop, stress, payload, deadline)
        service_worker = pool.submit(service, starts, stop, probe, cpu, deadline)
        with source.open("rb", buffering=0) as reader, target.open("x+b") as writer:
            try:
                os.posix_fadvise(reader.fileno(), 0, 0, os.POSIX_FADV_DONTNEED)
                before = block_totals(devices, sequence)
                start = time.monotonic()
                stop_at = start + (seconds or MAX_SECONDS)
                deadline[0] = start + (seconds or LOAD_SECONDS)
                telemetry_cpu = child_cpu_seconds()
                if sampler:
                    sampler.start(start, (("copy_before", pause[0]), ("pause", pause[1]),
                                          ("copy_after", seconds)))
                if coordinated:
                    competing_process = competitor[0]
                    send_start(competing_process, start)
                    if aux:
                        send_start(aux[0], start)
                starts.set()
                while (seconds or copied < PAYLOAD_BYTES) and time.monotonic() < stop_at:
                    sample_start = time.monotonic()
                    if telemetry:
                        observation = sample(box, devices)
                        observed = observation["window_ms"] / 1000
                        telemetry_wall += time.monotonic() - sample_start
                        telemetry_window += observed
                        if time.monotonic() >= stop_at:
                            if sampler:
                                sampler.tick(time.monotonic())
                            break
                        sampled += 1
                        if (all(row["iowait_pct"] is not None for row in observation["logical_cpus"])
                                and all(observation[role] is not None for role in ("source", "destination"))):
                            covered_window += observed
                        update_peaks(peaks, observation)
                        if calibration:
                            calibration.observe(observation, observed)
                        for group in observation["comparisons"]:
                            key = str(group["limits"]["iowait_pct"])
                            reasons = sorted({f"{r['resource']}:{r['metric']}" for r in group["coincident_reasons"]})
                            observations[key]["+".join(reasons) or "clear"] += 1
                        budget = pacer.permit(observation)
                    else:
                        # Matched ungated reference with the same sampling cadence.
                        time.sleep(WINDOW_MS / 1000)
                        if time.monotonic() >= stop_at:
                            break
                        budget = 8
                    now = time.monotonic()
                    if coordinated:
                        holding = start + pause[0] <= now < start + pause[1]
                        if holding and pause_start is None:
                            pause_start = now
                            if sampler:
                                sampler.mark(now, "pause")
                        if not holding and pause_start is not None and pause_end is None:
                            pause_end = now
                            epochs_at_resume = epochs
                            if sampler:
                                sampler.mark(now, "copy_after")
                        if holding:
                            budget = 0
                            if telemetry and pause_start <= sample_start:
                                if last_pressure is None or sample_start - last_pressure > WINDOW_MS / 1000:
                                    pause_pressure.current.clear()
                                pause_pressure.observe(observation, observed)
                                pause_observed += observed
                                last_pressure = now
                    if tracker:
                        tracker.observe(holding)
                    if sampler:
                        sampler.tick(now)
                    windows += 1
                    paused += int(budget == 0)
                    data = reader.read(budget * CHUNK) if budget else b""
                    if writer.write(data) != len(data):
                        raise RuntimeError("short payload write")
                    copied += len(data)
                    offset += len(data)
                    peak_staging = max(peak_staging, offset)
                    if seconds and offset == PAYLOAD_BYTES:
                        check_start = time.monotonic()
                        verify_epoch(writer, expected)
                        verification += time.monotonic() - check_start
                        epochs += 1
                        offset = 0
                        os.posix_fadvise(reader.fileno(), 0, 0, os.POSIX_FADV_DONTNEED)
                        reader.seek(0)
                telemetry_cpu = child_cpu_seconds() - telemetry_cpu
                writer.flush()
                os.fdatasync(writer.fileno())
                elapsed = time.monotonic() - start
            finally:
                stop.set()
                starts.set()
        cpu_cycles, cpu_coverage = cpu_worker.result()
        if load:
            if coordinated:
                evidence = read_outcome(competing_process)
                totals = evidence["totals"]
                writer_pause = [bool(stamp and pause_start and pause_end and pause_start <= stamp < pause_end)
                                for stamp in evidence["pause_hits"]]
            else:
                totals = [worker.result() for worker in writers]
            block_writes = sum(count for count, _, _ in totals)
            assert block_writes <= load.writers * write_budget(load, seconds, len(payload))
            spans = [(start, end) for count, start, end in totals if count]
            block_coverage = min(end - start for start, end in spans) if len(spans) == load.writers else 0.0
        else:
            block_writes, block_coverage = block_worker.result()
        latencies, probe_coverage = service_worker.result()
        auxiliary_outcome = read_outcome(aux[0]) if aux else None

    counters = block_delta(before, block_totals(devices, sequence))
    with target.open("rb") as f:
        sha = hashlib.file_digest(f, "sha256").hexdigest()
    with source.open("rb") as f:
        valid_prefix = hashlib.sha256(f.read(offset)).hexdigest()
    if sha != valid_prefix or (offset == PAYLOAD_BYTES and sha != expected):
        raise RuntimeError("copied data failed integrity check")
    for path in (target, *(path for path, _ in fixtures)):
        path.unlink()
    row = validate_row({
        "policy": policy, "seed": SEED,
        "complete": (epochs > 0 if seconds else copied == PAYLOAD_BYTES),
        "duration_target_s": seconds, "verified_epochs": epochs,
        "verified_final_prefix_bytes": offset, "peak_output_file_bytes": peak_staging,
        "epoch_sync_verify_seconds": verification,
        "telemetry_wall_s": telemetry_wall, "telemetry_observed_window_s": telemetry_window,
        "telemetry_excess_wall_s": max(0, telemetry_wall - telemetry_window),
        "telemetry_child_cpu_s": telemetry_cpu,
        "useful_bytes": copied, "block_bytes": counters, "copy_sync_seconds": elapsed,
        "useful_mib_per_second": copied / 2**20 / elapsed, "sha256": sha,
        "cpu_hashes": cpu_cycles, "competing_writes": block_writes,
        "competing_payload_bytes": block_writes * len(payload),
        "coverage_seconds": {"cpu": cpu_coverage, "block": block_coverage,
                             "probe": probe_coverage, "telemetry": covered_window},
        "probe_count": len(latencies), "probe_p50_ms": percentile(latencies, 0.5),
        "probe_p95_ms": percentile(latencies, 0.95),
        "observed_peaks": peaks, "sample_windows": sampled, "pacing_windows": windows,
        "paused_windows": paused, "reason_sets": observations,
    })
    if calibration:
        regime = "busy_without_queue" if load.writers == 1 else "queue"
        row["calibration"] = calibration.result(
            regime, seconds, row["valid"] and len(spans) == load.writers
            and min(cpu_coverage, block_coverage, probe_coverage) >= seconds * 0.8, covered_window,
        )
        row["load"] = {"writers": load.writers, "cap_mib_per_s": load.mib_per_second,
                       "pattern": load.pattern,
                       "per_writer_writes": [count for count, _, _ in totals]}
    if coordinated:
        measurement = sampler.report() if sampler else None
        row["coordinated"] = {"enabled": measure, "writers_during_pause": writer_pause,
                              "measurement": measurement,
                              "pause_pressure": pause_pressure.result(
                                  regime, pause[1] - pause[0],
                                  row["valid"] and pause_observed >= 0.9 * (pause[1] - pause[0]),
                                  pause_observed)}
        if tracker:
            row["coordinated"]["depth"] = tracker.report(pause_start, pause_end)
            row["coordinated"]["recovered_verified_epochs"] = (
                epochs - epochs_at_resume if epochs_at_resume is not None else 0)
        if auxiliary_outcome:
            first, last = auxiliary_outcome["first"], auxiliary_outcome["last"]
            row["coordinated"]["auxiliary"] = {
                **auxiliary_outcome,
                "inside_pause": bool(first and pause_start and pause_end and pause_start <= first <= last < pause_end),
                "attribution": attribute_auxiliary(measurement, aux_unit, auxiliary_outcome) if measurement else None,
            }
    return row


def coordinated_pairs(box, devices, sequence, source, target, digest, payload, units, auxiliary=False):
    groups = cgroups(units)
    sampler = Sampler(devices, groups)
    baseline_start = time.monotonic()
    sampler.start(baseline_start, (("baseline", 30),))
    for index in range(30):
        time.sleep(max(0, baseline_start + index + 0.5 - time.monotonic()))
        sampler.tick(time.monotonic())
    baseline = sampler.report()
    pairs = []
    for i, load in enumerate((Load(1, 32), Load(12, 64))):
        pair = []
        for enabled in ((False, True) if i == 0 else (True, False)):
            pair.append(trial(box, devices, sequence, source, target, digest, payload,
                              "reference", 15, load, coordinated=True, measure=enabled, units=units, auxiliary=auxiliary))
        pairs.append(pair)
    copy_valid = all(row["valid"] and all(row["coordinated"]["writers_during_pause"])
                     for pair in pairs for row in pair)
    measured = [row["coordinated"]["measurement"] for pair in pairs for row in pair
                if row["coordinated"]["enabled"]]
    attribution_qualified = auxiliary and all(
        row["coordinated"]["auxiliary"]["inside_pause"] and
        (not row["coordinated"]["enabled"] or row["coordinated"]["auxiliary"]["attribution"]["qualified"])
        for pair in pairs for row in pair)
    emit_report({"baseline": baseline, "pairs": pairs, "copy_load_valid": copy_valid,
                 "attribution_qualified": attribution_qualified,
                 "sustained_pressure_qualified": all(row["coordinated"]["pause_pressure"]["sufficient"]
                                                     for pair in pairs for row in pair),
                 "core_telemetry_qualified": baseline["core_qualified"] and
                 all(row["core_qualified"] for row in measured),
                 "full_telemetry_qualified": baseline["full_qualified"] and
                 all(row["full_qualified"] for row in measured)})
    if not copy_valid:
        raise RuntimeError("incomplete fixture or writer inactive during a controlled copy pause")


def depth_trial(box, devices, sequence, source, target, digest, payload, seconds, pause, load, enabled):
    row = trial(box, devices, sequence, source, target, digest, payload, "reference", seconds,
                load, coordinated=True, measure=enabled, pause=pause, depth=True)
    result = row["coordinated"]
    valid = row["valid"] and all(result["writers_during_pause"]) and result["recovered_verified_epochs"] > 0
    return row, valid


def calibrate_depth(box, devices, sequence, source, target, digest, payload):
    results = {}
    valid = True
    for rotation, position, (writers, pattern), pair_order in balanced_trials():
        key = f"{writers}:{pattern}"
        for enabled in pair_order:
            row, recovered = depth_trial(box, devices, sequence, source, target, digest,
                                         payload, 15, (5, 9), Load(writers, 32, pattern), enabled)
            valid = valid and recovered
            state = row["coordinated"]
            target_regime = "busy_without_queue" if writers == 1 else "queue"
            eligible = recovered and state["depth"]["qualified"][target_regime]
            if enabled:
                eligible = eligible and state["measurement"]["core_qualified"]
            results.setdefault(key, []).append(eligible)
            emit_report({"depth_calibration": {"rotation": rotation, "position": position,
                                               "target_regime": target_regime, "qualified": eligible,
                                               "copy_load_recovered": recovered, "row": row}})
    emit_report({"depth_summary": {key: {"rows": len(flags), "qualified_rows": sum(flags),
                                         "qualified": all(flags)}
                                  for key, flags in sorted(results.items())},
                 "copy_load_recovered": valid})
    if not valid:
        raise RuntimeError("incomplete depth fixture or copy did not recover after its pause")


def benchmark(box, image, directory, seconds, repetitions, timed_smoke, calibrate, coordinated=False, units=(), attribution=False, depth=False):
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
            if depth:
                calibrate_depth(box, devices, sequence, source, target_mount, expected, payload[:128*1024])
                return
            if coordinated or attribution:
                coordinated_pairs(box, devices, sequence, source, target_mount, expected,
                                  payload[:128*1024], units, auxiliary=attribution)
                return
            if calibrate:
                for writers in (1, 12):
                    for cap in (16, 32, 64):
                        row = trial(box, devices, sequence, source, target_mount, expected,
                                    payload[:128*1024], "reference", 15, Load(writers, cap))
                        print(json.dumps(row, sort_keys=True), flush=True)
                return
            all_results = []
            policies = list(POLICIES)
            rng.shuffle(policies)
            for repetition in range(repetitions):
                order = trial_order(policies, repetition, paired=bool(seconds))
                print(json.dumps({"seed": SEED, "repetition": repetition + 1,
                                  "order": order, "expected_sha256": expected}), flush=True)
                results = []
                for policy in order:
                    outcome = trial(box, devices, sequence, source, target_mount,
                                    expected, payload[:128*1024], policy, seconds)
                    outcome["repetition"] = repetition + 1
                    print(json.dumps(outcome, sort_keys=True), flush=True)
                    results.append(outcome)
                if not seconds:
                    require_reference(next(row for row in results if row["policy"] == "reference"))
                all_results.extend(results)
            if timed_smoke:
                result = trial(box, devices, sequence, source, target_mount,
                               expected, payload[:128*1024], "reference", 1.5)
                require_reference(result)
                if result["verified_epochs"] < 2 or result["copy_sync_seconds"] < 1.5:
                    raise RuntimeError("timed smoke did not cover repeated epochs")
                control = trial(box, devices, sequence, source, target_mount,
                                expected, payload[:128*1024], CONTROL, 1.5)
                require_reference(control)
                if control["sample_windows"] or control["telemetry_child_cpu_s"] != 0:
                    raise RuntimeError("control unexpectedly sampled telemetry")
                print(json.dumps({"timed_smoke": result, "timed_control": control}, sort_keys=True), flush=True)
                for writers in (1, 12):
                    row = trial(box, devices, sequence, source, target_mount, expected,
                                payload[:128*1024], "reference", 1.5, Load(writers, 16))
                    require_reference(row)
                    if not all(row["load"]["per_writer_writes"]) or row["calibration"]["complete_window_s"] <= 0:
                        raise RuntimeError("calibration smoke did not exercise its writers and telemetry")
                    print(json.dumps({"calibration_smoke": row}, sort_keys=True), flush=True)
                row = trial(box, devices, sequence, source, target_mount, expected,
                            payload[:128*1024], "reference", 8, Load(1, 16),
                            coordinated=True, measure=True, pause=(2, 5), auxiliary=True)
                require_reference(row)
                result = row["coordinated"]
                measurement = result["measurement"]
                unit = result["auxiliary"]["attribution"]["unit"]
                if (not result["auxiliary"]["inside_pause"] or not result["auxiliary"]["attribution"]["qualified"]
                        or not all(result["writers_during_pause"]) or not measurement["core_qualified"]
                        or set(measurement["cgroups"]) != {"box", "competitor", unit}
                        or len({tuple(group["identity"]) for group in measurement["cgroups"].values()}) != 3):
                    raise RuntimeError(f"coordinated smoke incomplete: {result}")
                emit_report({"coordinated_smoke": row})
                for enabled in (False, True):
                    depth_row, recovered = depth_trial(box, devices, sequence, source, target_mount,
                                                        expected, payload[:128*1024], 8, (2, 5),
                                                        Load(1, 32, "burst"), enabled)
                    result = depth_row["coordinated"]
                    if (not recovered or result["depth"]["sample_count"] < 20
                            or not result["depth"]["coverage_qualified"]):
                        raise RuntimeError(f"depth smoke did not cover pause and recovery: {result}")
                    emit_report({"depth_smoke": depth_row})
            if seconds:
                summary = summarize(all_results)
                print(json.dumps({"summary": summary}, sort_keys=True), flush=True)
                if not summary["sufficient"]:
                    raise RuntimeError("insufficient valid trials or matched telemetry pairs")
    finally:
        if int((sysfs / "diskseq").read_text()) != sequence:
            raise RuntimeError("refusing to detach a different loop attachment")
        attached_image(sysfs,image,expected_image)
        run("losetup","--detach",node)


def require_reference(outcome):
    if (not outcome["valid"]
            or outcome["block_bytes"]["destination"]["written_bytes"] == 0):
        raise RuntimeError("reference trial did not exercise all workload paths")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("box", type=Path)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--seconds", type=int, choices=(60, 90, 120),
                      help="fixed-duration trial, six balanced repetitions per policy")
    mode.add_argument("--timed-smoke", action="store_true",
                      help="also check repeated epochs in one short fixed-duration trial")
    mode.add_argument("--calibrate", action="store_true", help="bounded block-pressure calibration only")
    mode.add_argument("--coordinated", action="store_true")
    mode.add_argument("--attribution", action="store_true")
    mode.add_argument("--depth-calibration", action="store_true")
    parser.add_argument("--observe-service", action="append", default=[], metavar="UNIT")
    args = parser.parse_args()
    if args.observe_service and not (args.coordinated or args.attribution):
        parser.error("--observe-service requires --coordinated or --attribution")
    if os.geteuid() != 0 or int(os.environ["BOX_TEST_PARENT_MNT"]) == os.stat("/proc/self/ns/mnt").st_ino:
        raise RuntimeError("run only in a disposable private mount namespace")
    box = args.box.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="box-pressure-vm-") as scratch:
        directory = Path(scratch).resolve()
        compose(directory)
        benchmark(box, directory / "candidate.img", directory, args.seconds,
                  REPETITIONS if args.seconds else 1, args.timed_smoke, args.calibrate,
                  args.coordinated, args.observe_service, args.attribution, args.depth_calibration)


if __name__ == "__main__":
    main()
