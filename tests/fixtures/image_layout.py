"""Exercise a fixed Raspberry Pi-style layout using only private regular files."""
import json
import os
from pathlib import Path
import shutil
import stat
import subprocess
import tempfile
import unittest
from unittest.mock import patch

SECTOR = 512
DISK_ID = "43a901ef"
IMAGE_BYTES = 81 * 1024 * 1024
# start, sector count, DOS type
PARTITIONS = ((2048, 131072, "c"), (133120, 32768, "83"))


def run(*args, data=None):
    return subprocess.run(
        args, input=data, capture_output=True, check=True, timeout=30,
        env={**os.environ, "LC_ALL": "C", "MTOOLSRC": "/dev/null"},
    ).stdout


def identity(path):
    info = path.lstat()
    if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
        raise ValueError("expected an exclusive regular image")
    return (info.st_dev, info.st_ino, info.st_size)


def partition_id(number):
    return f"PARTUUID={DISK_ID}-{number:02x}"


def references():
    return (
        f"console=tty1 root={partition_id(2)} rootfstype=ext4 rootwait\n",
        f"{partition_id(2)} / ext4 defaults 0 1\n"
        f"{partition_id(1)} /boot/firmware vfat defaults 0 2\n",
    )


def transfer(source, target, size):
    while size:
        data = source.read(min(size, 1024 * 1024))
        if not data:
            raise ValueError("truncated partition")
        target.write(data)
        size -= len(data)


def compose(directory, commandline=None):
    image = directory / "candidate.img"
    # Exclusive creation happens before invoking any disk utility.
    with image.open("xb") as stream:
        stream.truncate(IMAGE_BYTES)
    expected = identity(image)
    table = f"label: dos\nlabel-id: 0x{DISK_ID}\nunit: sectors\n\n"
    table += "".join(f"start={s}, size={n}, type={t}\n" for s, n, t in PARTITIONS)
    run("sfdisk", "--no-reread", "--no-tell-kernel", "--wipe", "never",
        "--wipe-partitions", "never", image, data=table.encode())

    cmdline, fstab = references()
    cmd = directory / "cmdline.txt"
    cmd.write_text(cmdline if commandline is None else commandline, encoding="ascii")
    boot = directory / "firmware.fat"
    with boot.open("xb") as stream:
        stream.truncate(PARTITIONS[0][1] * SECTOR)
    run("mformat", "-i", boot, "-F", "-v", "BOXBOOT", "::")
    run("mcopy", "-i", boot, cmd, "::cmdline.txt")

    root_tree = directory / "root-tree"
    (root_tree / "etc").mkdir(parents=True)
    (root_tree / "boot/firmware").mkdir(parents=True)
    (root_tree / "etc/fstab").write_text(fstab, encoding="ascii")
    root = directory / "root.ext4"
    with root.open("xb") as stream:
        stream.truncate(PARTITIONS[1][1] * SECTOR)
    run("mke2fs", "-q", "-t", "ext4", "-L", "BOXROOT", "-d", root_tree, root)

    with image.open("r+b") as output:
        for (start, count, _), part in zip(PARTITIONS, (boot, root), strict=True):
            output.seek(start * SECTOR)
            with part.open("rb") as source:
                transfer(source, output, count * SECTOR)
        output.flush()
        os.fsync(output.fileno())
    verify(image, expected)
    parent = os.open(directory, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(parent)
    finally:
        os.close(parent)
    return expected


def verify(image, expected):
    if identity(image) != expected or expected[2] != IMAGE_BYTES:
        raise ValueError("image identity or size changed")
    table = json.loads(run("sfdisk", "--json", image))["partitiontable"]
    entries = tuple((p["start"], p["size"], p["type"]) for p in table["partitions"])
    if (table["label"], table["id"], table["unit"], table["sectorsize"], entries) != (
        "dos", f"0x{DISK_ID}", "sectors", SECTOR, PARTITIONS,
    ):
        raise ValueError("unexpected partition table")

    with tempfile.TemporaryDirectory(dir=image.parent) as scratch:
        paths = [Path(scratch) / name for name in ("fat", "ext4")]
        with image.open("rb") as source:
            for (start, count, _), part in zip(PARTITIONS, paths, strict=True):
                source.seek(start * SECTOR)
                with part.open("xb") as output:
                    transfer(source, output, count * SECTOR)
        fat, root = paths
        for part, filesystem in ((fat, b"vfat"), (root, b"ext4")):
            if run("blkid", "-p", "-s", "TYPE", "-o", "value", part).strip() != filesystem:
                raise ValueError("unexpected filesystem")
        if run("blkid", "-p", "-s", "VERSION", "-o", "value", fat).strip() != b"FAT32":
            raise ValueError("unexpected FAT version")
        actual = (
            run("mtype", "-i", fat, "::cmdline.txt").decode("ascii"),
            run("debugfs", "-R", "cat /etc/fstab", root).decode("ascii"),
        )
        if actual != references():
            raise ValueError("boot references differ")


class ImageLayout(unittest.TestCase):
    def test_composition_and_identity(self):
        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp)
            receipt = compose(directory)
            image = directory / "candidate.img"
            self.assertEqual(identity(image), receipt)
            with self.assertRaises(FileExistsError):
                compose(directory)
            verify(image, receipt)
            previous = directory / "previous.img"
            image.rename(previous)
            shutil.copyfile(previous, image)
            with self.assertRaisesRegex(ValueError, "identity"):
                verify(image, receipt)
            with previous.open("r+b") as stream:
                stream.truncate(IMAGE_BYTES - SECTOR)
            with self.assertRaisesRegex(ValueError, "size"):
                verify(previous, receipt)

    def test_sync_errors_withhold_receipt(self):
        for failed_call in (1, 2):
            with self.subTest(failed_call=failed_call), tempfile.TemporaryDirectory() as tmp:
                real_sync = os.fsync
                calls = 0

                def sync(fd):
                    nonlocal calls
                    calls += 1
                    if calls == failed_call:
                        raise OSError("fixture sync failure")
                    real_sync(fd)

                with patch("os.fsync", side_effect=sync):
                    with self.assertRaisesRegex(OSError, "fixture sync failure"):
                        compose(Path(tmp))
                self.assertEqual(calls, failed_call)

    def test_same_size_partition_identity_change(self):
        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp)
            receipt = compose(directory)
            image = directory / "candidate.img"
            with image.open("r+b") as stream:
                stream.seek(440)  # DOS disk signature
                stream.write(bytes.fromhex("11223344"))
            with self.assertRaisesRegex(ValueError, "partition table"):
                verify(image, receipt)

    def test_stale_firmware_reference_withholds_receipt(self):
        with tempfile.TemporaryDirectory() as tmp:
            with self.assertRaisesRegex(ValueError, "boot references"):
                compose(Path(tmp), "root=PARTUUID=00000000-02 rootfstype=ext4\n")

    def test_partition_extent_must_match_fixed_geometry(self):
        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp)
            receipt = compose(directory)
            image = directory / "candidate.img"
            with image.open("r+b") as stream:
                # Extend the second DOS partition one sector past EOF.
                stream.seek(446 + 16 + 12)
                stream.write((PARTITIONS[1][1] + 1).to_bytes(4, "little"))
            with self.assertRaisesRegex(ValueError, "partition table"):
                verify(image, receipt)

    def test_stale_fstab_in_assembled_ext4(self):
        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp)
            receipt = compose(directory)
            image = directory / "candidate.img"
            root = directory / "root.ext4"
            stale = directory / "stale-fstab"
            stale.write_text(
                references()[1].replace(partition_id(1), partition_id(2)),
                encoding="ascii",
            )
            run("debugfs", "-w", "-R", "rm /etc/fstab", root)
            run("debugfs", "-w", "-R", f'write "{stale}" /etc/fstab', root)
            self.assertEqual(
                run("debugfs", "-R", "cat /etc/fstab", root),
                stale.read_bytes(),
            )
            start, count, _ = PARTITIONS[1]
            with image.open("r+b") as output, root.open("rb") as source:
                output.seek(start * SECTOR)
                transfer(source, output, count * SECTOR)
            with self.assertRaisesRegex(ValueError, "boot references"):
                verify(image, receipt)

    def test_image_aliases_rejected(self):
        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp)
            receipt = compose(directory)
            image = directory / "candidate.img"
            alias = directory / "alias.img"
            alias.symlink_to(image)
            with self.assertRaisesRegex(ValueError, "exclusive regular image"):
                verify(alias, receipt)
            alias.unlink()
            os.link(image, alias)
            with self.assertRaisesRegex(ValueError, "exclusive regular image"):
                verify(image, receipt)
            alias.unlink()
            verify(image, receipt)


if __name__ == "__main__":
    unittest.main(verbosity=2)
