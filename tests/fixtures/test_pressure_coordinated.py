from pathlib import Path
from types import SimpleNamespace
import unittest
from unittest.mock import patch

from pressure_vm import attribute_auxiliary
from pressure_coordinated import Coverage, Sampler, cgroups, delta, disk_delta, io_stat, psi


class CoverageTest(unittest.TestCase):
    def test_missing_tick_and_phase_boundary_break_runs(self):
        tracker = Coverage()
        for tick, phase in [(1, "copy"), (2, "copy"), (4, "copy"),
                            (5, "mixed"), (6, "pause"), (7, "copy")]:
            tracker.observe(tick, phase, {"source"})
        report = tracker.report({"copy": 5, "pause": 1}, ("source", "swap"))
        self.assertEqual(report["copy"]["source"]["longest_ticks"], 2)
        self.assertFalse(report["copy"]["source"]["qualified"])
        self.assertTrue(report["pause"]["source"]["qualified"])
        self.assertFalse(report["pause"]["swap"]["qualified"])

    def test_threshold_uses_expected_not_observed_ticks(self):
        tracker = Coverage()
        for tick in range(1, 10):
            tracker.observe(tick, "copy", {"block"})
        self.assertTrue(tracker.report({"copy": 10}, ("block",))["copy"]["block"]["qualified"])
        self.assertFalse(tracker.report({"copy": 11}, ("block",))["copy"]["block"]["qualified"])

    def test_skip_and_transition_are_mixed_and_do_not_count(self):
        with patch("pressure_coordinated.Disk") as disk:
            disk.side_effect = [SimpleNamespace(number="7:1", backing="7:0"),
                                SimpleNamespace(number="7:2", backing="7:0")]
            sampler = Sampler([Path("source"), Path("target")], {})
        zero = (0,) * 11
        snap = ({"source": zero, "destination": zero}, {"some": 0, "full": 0},
                {"pswpin": 0, "pswpout": 0}, {})
        with patch.object(sampler, "snapshot", return_value=snap):
            sampler.start(100, (("copy", 3), ("pause", 6)))
            sampler.tick(100.5)
            sampler.tick(101.5)
            sampler.tick(103.5)
            sampler.mark(103.6, "pause")
            sampler.tick(104.5)
            sampler.tick(105.5)
        self.assertEqual([x["phase"] for x in sampler.trace], ["mixed", "copy", "mixed", "mixed", "pause"])
        self.assertEqual(sampler.coverage.seen["copy", "source"], 1)
        self.assertEqual(sampler.coverage.seen["pause", "source"], 1)
        self.assertEqual(sampler.expected["pause"], 2)

    def test_counter_reset_and_absence_are_missing(self):
        self.assertIsNone(delta({"some": 9}, {"some": 1}))
        self.assertIsNone(delta({"some": 9}, None))
        self.assertIsNone(disk_delta((3,) * 11, (0,) * 11, 1))
        self.assertEqual(disk_delta((0,) * 11, (1,) * 11, 1)["read_bytes"], 512)

    def test_parsers_keep_scope_and_psis_separate(self):
        self.assertEqual(psi("some avg10=0.01 total=10\nfull avg10=0.00 total=2"),
                         {"some": 10, "full": 2})
        self.assertEqual(io_stat("7:0 rbytes=523\n7:1 wbytes=5 wios=6", {"7:1"}),
                         {"7:1": {"wbytes": 5, "wios": 6}})

    def test_nested_groups_are_rejected(self):
        with patch("pressure_coordinated.read", return_value="/system.slice"), patch(
            "pressure_coordinated.subprocess.run",
            return_value=SimpleNamespace(stdout="/system.slice/fixture.service"),
        ):
            with self.assertRaisesRegex(ValueError, "overlapping"):
                cgroups(["fixture.service"])


class AuxiliaryAttributionTest(unittest.TestCase):
    @staticmethod
    def window(phase, parent, partition):
        return {"phase": phase, "cgroup_io": {
            "aux": {"7:0": parent, "7:2": partition},
            "competitor": {"7:0": {"wbytes": 4000}, "7:2": None},
        }}

    def setUp(self):
        self.report = {
            "devices": {"destination": {"dev": "7:2", "parent_dev": "7:0"}},
            "coverage": {phase: {"core": {"expected": 1}} for phase in ("copy_before", "pause")},
            "windows": [
                self.window("copy_before", {"wbytes": 0}, None),
                self.window("pause", {"wbytes": 512}, None),
                self.window("mixed", {"wbytes": 4096}, {"wbytes": 4096}),
            ],
        }

    def attribution(self, payload=512):
        return attribute_auxiliary(self.report, "aux", {"bytes": payload})

    def test_observed_zero_qualifies_parent_only(self):
        result = self.attribution()
        self.assertEqual(result["before_wbytes_by_layer"], {"7:0": 0, "7:2": None})
        self.assertEqual(result["matched_layers"], ["7:0"])
        self.assertFalse(self.attribution(768)["qualified"])
        self.report["windows"][0] = self.window("copy_before", {"wbytes": 512}, None)
        self.assertFalse(self.attribution()["qualified"])

    def test_null_row_or_missing_wbytes_does_not_imply_zero(self):
        for index, (phase, field) in enumerate(
            (("copy_before", "before_wbytes_by_layer"), ("pause", "pause_wbytes_by_layer"))
        ):
            original = self.report["windows"][index]
            for row in (None, {"rios": 1}, {"wbytes": None}):
                with self.subTest(phase=phase, row=row):
                    self.report["windows"][index] = self.window(phase, row, None)
                    result = self.attribution()
                    self.assertIsNone(result[field]["7:0"])
                    self.assertFalse(result["qualified"])
            self.report["windows"][index] = original

    def test_absent_or_partial_window_coverage_does_not_qualify(self):
        for index, (phase, field) in enumerate(
            (("copy_before", "before_wbytes_by_layer"), ("pause", "pause_wbytes_by_layer"))
        ):
            with self.subTest(phase=phase):
                original = self.report["windows"].pop(index)
                result = self.attribution()
                self.assertIsNone(result[field]["7:0"])
                self.assertFalse(result["qualified"])
                self.report["windows"].insert(index, original)
                self.report["coverage"][phase]["core"]["expected"] = 2
                self.assertIsNone(self.attribution()[field]["7:0"])
                self.assertFalse(self.attribution()["qualified"])
                self.report["coverage"][phase]["core"]["expected"] = 1


if __name__ == "__main__":
    unittest.main()
