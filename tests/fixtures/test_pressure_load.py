"""Synthetic controls for block-pressure calibration accounting."""
import unittest

from pressure_load import Coverage, Load, write_budget


def observation(busy, mean, current, wait):
    return {"destination": {"busy_pct": busy, "queue_mean": mean, "queue_now": current},
            "logical_cpus": [{"iowait_pct": wait}]}


class Calibration(unittest.TestCase):
    def test_hard_rate_and_duration_bounds(self):
        for writers in (1, 12):
            load = Load(writers, 64)
            self.assertLessEqual(write_budget(load, 15, 131072) * writers * 131072, 960 * 2**20)
        with self.assertRaises(ValueError):
            Load(13, 64)
        with self.assertRaises(ValueError):
            write_budget(Load(1, 16), 16, 131072)

    def test_separates_busy_queue_and_coincident_iowait(self):
        trace = Coverage()
        trace.observe(observation(95, 8, 8, 50), .5)
        trace.observe(observation(96, 8, 8, 71), .5)
        trace.observe(observation(94, 9, 8, 76), .5)
        trace.observe(observation(98, 9, 12, 30), .5)
        self.assertEqual(trace.counts["busy_without_queue"], 1)
        self.assertEqual(trace.counts["queue_without_busy"], 1)
        self.assertEqual(trace.counts["busy_and_queue"], 1)
        self.assertEqual(trace.counts["iowait_75_with_block"], 1)
        self.assertEqual(trace.counts["iowait_70_only"], 0)

    def test_window_gaps_and_incomplete_load_cannot_pass(self):
        trace = Coverage()
        trace.observe(observation(97, 1, 1, 30), 1.0)
        trace.observe(observation(97, 1, 1, None), .2)
        trace.observe(observation(97, 1, 1, 30), 1.0)
        self.assertFalse(trace.result("busy_without_queue", 2, True, 2)["sufficient"])
        trace.observe(observation(97, 1, 1, 30), 1.0)
        self.assertTrue(trace.result("busy_without_queue", 3, True, 3)["sufficient"])
        self.assertFalse(trace.result("busy_without_queue", 3, False, 3)["sufficient"])
        self.assertFalse(trace.result("busy_without_queue", 4, True, 2)["sufficient"])


if __name__ == "__main__":
    unittest.main()
