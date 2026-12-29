"""Compare diagnostic samples over a bounded scratch-directory rsync."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import statistics
import subprocess
import tempfile
import threading
import time


def tree_digest(directory):
    digest = hashlib.sha256()
    for path in sorted(directory.iterdir()):
        digest.update(path.name.encode())
        with path.open("rb") as stream:
            digest.update(hashlib.file_digest(stream, "sha256").digest())
    return digest.hexdigest()


def trial(executable, directory, rate, payload):
    source, target = directory / "source", directory / "target"
    source.mkdir()
    target.mkdir()
    for index in range(8):
        (source / f"{index}.bin").write_bytes(payload)
    expected = tree_digest(source)
    useful = sum(path.stat().st_size for path in source.iterdir())

    stop = threading.Event()
    latency = []

    def probe():
        while not stop.is_set():
            start = time.monotonic()
            with (source / "0.bin").open("rb") as fd:
                fd.read(4096)
            latency.append((time.monotonic() - start) * 1000)
            stop.wait(0.02)

    samples = []
    args = ["rsync", "-a", "--whole-file", "--fsync"]
    if rate:
        args.append(f"--bwlimit={rate}")
    start = time.monotonic()
    worker = threading.Thread(target=probe)
    worker.start()
    try:
        with subprocess.Popen([*args, f"{source}/", f"{target}/"]) as rsync:
            finished = []

            def wait_for_copy():
                rsync.wait()
                finished.append(time.monotonic())

            observer = threading.Thread(target=wait_for_copy)
            observer.start()
            try:
                while observer.is_alive():
                    result = subprocess.run(
                        [executable, "pressure-sample", "--window-ms", "100", "--psi"],
                        capture_output=True, check=True, timeout=10,
                    )
                    if observer.is_alive():
                        samples.append(json.loads(result.stdout))
            finally:
                if rsync.poll() is None:
                    rsync.terminate()
                observer.join()
            if rsync.returncode != 0:
                raise subprocess.CalledProcessError(rsync.returncode, args)
        elapsed = finished[0] - start
    finally:
        stop.set()
        worker.join()
    verification = time.monotonic()
    if tree_digest(target) != expected:
        raise RuntimeError("restored bytes differ")
    verification = time.monotonic() - verification
    return {
        "fixed_limit_kib_per_second": rate or None,
        "useful_bytes": useful,
        "copy_observed_seconds": elapsed,
        "useful_mib_per_second": useful / (1024 * 1024) / elapsed,
        "verification_seconds": verification,
        "probe_count": len(latency),
        "probe_median_ms": statistics.median(latency),
        "probe_max_ms": max(latency),
        "samples": len(samples),
        "samples_with_reasons": {
            str(threshold): sum(
                bool(group["coincident_reasons"])
                for sample in samples
                for group in sample["comparisons"]
                if group["limits"]["iowait_pct"] == threshold
            )
            for threshold in (50, 70, 75)
        },
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("executable", type=Path)
    args = parser.parse_args()
    executable = args.executable.resolve(strict=True)
    payload = os.urandom(1024 * 1024)
    with tempfile.TemporaryDirectory(prefix="box-pressure-") as tmp:
        for rate in (0, 4096):
            with tempfile.TemporaryDirectory(dir=tmp) as case:
                print(json.dumps(trial(executable, Path(case), rate, payload), sort_keys=True))


if __name__ == "__main__":
    main()
