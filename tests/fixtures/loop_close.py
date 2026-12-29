"""Run the Rust closure fixture against a throwaway partitioned loop image."""
import errno
import os
from pathlib import Path
import re
import stat
import subprocess
import sys
import tempfile
import time

from image_layout import compose, identity, run

TEST = "copy_lab::media_close::linux::loop_image::kernel_loop_close"


def attached_image(sysfs, image, expected):
    current = Path((sysfs / "loop/backing_file").read_text().rstrip("\n"))
    if current not in (image, image.with_name("original.img")):
        raise RuntimeError(f"unexpected loop backing file: {current}")
    if identity(current) != expected:
        raise RuntimeError("loop backing inode changed")


def wait_detached(sysfs, image):
    until = time.monotonic() + 10
    while time.monotonic() < until:
        try:
            current = (sysfs / "loop/backing_file").read_text().rstrip("\n")
        except FileNotFoundError:
            return
        except OSError as error:
            if error.errno != errno.ENODEV:
                raise
            # The attribute can be visible after its backing device is gone.
            # Wait for removal rather than attaching during teardown.
            time.sleep(0.05)
            continue
        if current != str(image):
            raise RuntimeError("loop was rebound while waiting for detach")
        time.sleep(0.05)
    raise RuntimeError("loop detach did not complete")


def wait_partitions(node):
    until = time.monotonic() + 10
    paths = [Path(f"{node}p{index}") for index in (1, 2)]
    while time.monotonic() < until:
        if all(path.exists() and stat.S_ISBLK(path.lstat().st_mode) for path in paths):
            return
        time.sleep(0.05)
    raise RuntimeError("loop partitions did not appear")


def test(harness, image, case):
    expected = identity(image)
    node = run("losetup", "--find", "--show", "--partscan", image).decode().strip()
    if not re.fullmatch(r"/dev/loop[0-9]+", node):
        raise RuntimeError(f"unexpected loop node: {node}")
    sysfs = Path("/sys/devices/virtual/block") / Path(node).name
    sequence = None
    try:
        attached_image(sysfs, image, expected)
        sequence = (sysfs / "diskseq").read_text().strip()
        old = sequence
        if case == "reuse":
            run("losetup", "--detach", node)
            sequence = None
            wait_detached(sysfs, image)
            try:
                run("losetup", "--partscan", node, image)
            except subprocess.CalledProcessError as exc:
                raise RuntimeError(f"loop reattach failed: {exc.stderr.decode(errors='replace').strip()}") from exc
            attached_image(sysfs, image, expected)
            sequence = (sysfs / "diskseq").read_text().strip()
            if sequence == old:
                raise RuntimeError("kernel did not advance diskseq on reattach")
        wait_partitions(node)
        for index, kind in ((1, b"vfat"), (2, b"ext4")):
            actual = run("blkid", "-p", "-s", "TYPE", "-o", "value", f"{node}p{index}")
            if actual.strip() != kind:
                raise RuntimeError("unexpected filesystem")
        env = {
            **os.environ,
            "BOX_LOOP_IMAGE": str(image),
            "BOX_LOOP_NAME": Path(node).name,
            "BOX_LOOP_OLD_SEQ": old,
            "BOX_LOOP_CASE": case,
            "BOX_TEST_PARENT_MNT": str(os.stat("/proc/self/ns/mnt").st_ino),
        }
        subprocess.run(
            ["unshare", "--mount", "--propagation", "private", harness,
             "--ignored", "--exact", TEST, "--nocapture"],
            check=True, timeout=30, env=env,
        )
    finally:
        if sequence is not None:
            if (sysfs / "diskseq").read_text().strip() != sequence:
                raise RuntimeError("refusing to detach a different loop attachment")
            attached_image(sysfs, image, expected)
            run("losetup", "--detach", node)


def main():
    with tempfile.TemporaryDirectory(prefix="box-loop-") as tmp:
        directory = Path(tmp).resolve()
        compose(directory)
        for case in ("success", "busy", "replace", "reuse"):
            test(sys.argv[1], directory / "candidate.img", case)


if __name__ == "__main__":
    main()
