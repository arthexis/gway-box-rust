from collections import Counter
from types import SimpleNamespace
import unittest
from unittest.mock import patch

from pressure_coordinated import diskstats
from pressure_depth import PausePressure, SETTINGS, balanced_trials
from pressure_load import burst_wait


def row(tick, busy=100, weighted=100, in_flight=1):
    return (0,) * 8 + (in_flight, tick * busy, tick * weighted)


class DepthTest(unittest.TestCase):
    def setUp(self):
        self.disk = SimpleNamespace(describe=lambda: {"dev": "259:2"}, number="259:2")

    def test_order_balances_position_predecessor_and_observation_arm(self):
        trials = list(balanced_trials())
        self.assertEqual(len(trials), 16)
        self.assertEqual(set(Counter((p, cfg) for _, p, cfg, _ in trials).values()), {1})
        self.assertEqual(set(Counter((cfg, order[0]) for _, _, cfg, order in trials).values()), {2})
        self.assertEqual(set(Counter((p, order[0]) for _, p, _, order in trials).values()), {2})
        previous = [(a[2], b[2]) for a, b in zip(trials, trials[1:]) if a[0] == b[0]]
        self.assertEqual(len(previous), len(SETTINGS) * (len(SETTINGS) - 1))
        self.assertEqual(set(Counter(previous).values()), {1})

    def test_burst_stays_within_its_active_half(self):
        self.assertEqual(burst_wait(0), 4)
        self.assertEqual(burst_wait(4), 0)
        self.assertEqual(burst_wait(7.99), 0)
        self.assertEqual(burst_wait(8), 4)
        self.assertEqual(burst_wait(12), 0)

    def test_adjacent_complete_deltas_reach_two_seconds(self):
        tracker = PausePressure(self.disk)
        for i in range(30):
            tracker.record(i / 10, i / 10 + 0.0001, row(i))
        report = tracker.report(0, 3)
        self.assertTrue(report["qualified"]["busy_without_queue"])
        self.assertFalse(report["qualified"]["queue"])

    def test_in_flight_peak_is_not_sustained_queue(self):
        tracker = PausePressure(self.disk)
        for i in range(30):
            tracker.record(i / 10, i / 10 + 0.0001, row(i, in_flight=12))
        self.assertFalse(any(tracker.report(0, 3)["qualified"].values()))

    def test_each_accumulated_counter_reset_breaks_contiguous_samples(self):
        names = ("read_ios", "read_merges", "read_sectors", "read_ms",
                 "write_ios", "write_merges", "write_sectors", "write_ms", "in_flight",
                 "busy_ms", "weighted_ms", "discard_ios", "discard_merges",
                 "discard_sectors", "discard_ms", "flush_ios", "flush_ms")
        for index, name in enumerate(names):
            if name == "in_flight":
                continue
            with self.subTest(counter=name):
                tracker = PausePressure(self.disk)
                for tick in range(30):
                    stats = [tick * 1000] * len(names)
                    stats[8] = 1
                    if tick >= 15:
                        stats[index] -= 2000
                    tracker.record(tick / 10, tick / 10 + 0.0001, tuple(stats))
                result = tracker.report(0, 3)
                self.assertEqual(result["gaps"], 1)
                self.assertEqual(result["sample_count"], 28)
                self.assertTrue(result["coverage_qualified"])
                self.assertLess(result["longest_s"]["queue"], 2)
                self.assertFalse(result["qualified"]["queue"])

    def test_in_flight_gauge_can_fall_without_breaking_a_streak(self):
        tracker = PausePressure(self.disk)
        for tick in range(30):
            stats = row(tick, weighted=1000, in_flight=12 if tick < 15 else 1)
            tracker.record(tick / 10, tick / 10 + 0.0001, stats)
        result = tracker.report(0, 3)
        self.assertEqual(result["gaps"], 0)
        self.assertTrue(result["qualified"]["queue"])

    def test_optional_diskstats_shape_change_cuts_the_streak(self):
        tracker = PausePressure(self.disk)
        for tick in range(30):
            stats = row(tick, weighted=1000)
            if tick < 15:
                stats += (tick,) * 6
            tracker.record(tick / 10, tick / 10 + 0.0001, stats)
        result = tracker.report(0, 3)
        self.assertEqual(result["gaps"], 1)
        self.assertTrue(result["coverage_qualified"])
        self.assertFalse(result["qualified"]["queue"])

    def test_diskstats_retains_optional_counters(self):
        rows = diskstats("7 0 loop0 " + " ".join(map(str, range(17))) + "\n"
                         + "7 1 loop0p1 " + " ".join(map(str, range(11))))
        self.assertEqual(rows["7:0"], tuple(range(17)))
        self.assertEqual(rows["7:1"], tuple(range(11)))

    def test_identity_loss_gap_and_boundary_break_streak(self):
        for cut in ("identity", "gap", "boundary"):
            with self.subTest(cut=cut):
                tracker = PausePressure(self.disk)
                for i in range(15):
                    tracker.record(i / 10, i / 10 + 0.0001, row(i, weighted=1000))
                if cut == "identity":
                    self.disk.valid = lambda: False
                    with patch("pressure_depth.time.monotonic", side_effect=(1.5, 1.5001)):
                        tracker.observe(True)
                if cut == "boundary":
                    tracker.observe(False)
                for i in range(17, 32):
                    tracker.record(i / 10, i / 10 + 0.0001, row(i, weighted=1000))
                self.assertLess(tracker.report(0, 3.2)["longest_s"]["queue"], 2)

    def test_sparse_windows_do_not_qualify_an_individual_streak(self):
        tracker = PausePressure(self.disk)
        for i in range(22):
            tracker.record(i / 10, i / 10 + 0.0001, row(i, weighted=1000))
        self.assertFalse(tracker.report(0, 4)["qualified"]["queue"])


if __name__ == "__main__":
    unittest.main()
