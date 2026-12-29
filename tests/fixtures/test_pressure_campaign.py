"""Deterministic coverage, balance and pairing checks for the long lab."""
import errno
from pathlib import Path
import unittest
from unittest.mock import patch

from loop_close import wait_detached

from pressure_campaign import CONTROL, POLICIES, REPETITIONS, summarize, trial_order, validate_row


def row(policy, repetition, **changes):
    return validate_row({
        "policy": policy, "repetition": repetition, "complete": True,
        "cpu_hashes": 200, "competing_writes": 125, "probe_count": 100,
        "probe_p95_ms": 0.5 if policy == CONTROL else 0.6,
        "sample_windows": 0 if policy == CONTROL else 550,
        "duration_target_s": 60,
        "coverage_seconds": {"cpu": 59, "block": 57, "probe": 59,
                             "telemetry": 0 if policy == CONTROL else 54},
        "useful_mib_per_second": 2.0, "telemetry_child_cpu_s": 0.2,
        "telemetry_excess_wall_s": 0.3, **changes,
    })


class Campaign(unittest.TestCase):
    def test_loop_detach_tolerates_sysfs_teardown_race(self):
        with patch.object(Path, "read_text", side_effect=[
            OSError(errno.ENODEV, "teardown"), FileNotFoundError()
        ]) as read, patch("loop_close.time.sleep") as wait:
            wait_detached(Path("/sys/fixture"), Path("/tmp/image"))
        self.assertEqual(read.call_count, 2)
        wait.assert_called_once()
        with patch.object(Path, "read_text", return_value="/tmp/foreign-image"):
            with self.assertRaisesRegex(RuntimeError, "rebound"):
                wait_detached(Path("/sys/fixture"), Path("/tmp/image"))

    def test_balance_and_alternating_pairs(self):
        orders = [trial_order(list(POLICIES), index, paired=True) for index in range(REPETITIONS)]
        positional = [[x for x in order if x != CONTROL] for order in orders]
        for position in range(len(POLICIES)):
            self.assertEqual({order[position] for order in positional}, set(POLICIES))
        self.assertEqual([order.index(CONTROL) - order.index("reference") for order in orders],
                         [-1, 1, -1, 1, -1, 1])

    def test_null_service_and_missing_load_are_retained_without_polluting_summary(self):
        rows = [row(policy, rep) for rep in range(REPETITIONS) for policy in (*POLICIES, CONTROL)]
        rows[2] = row(POLICIES[2], 0, probe_count=0, probe_p95_ms=None, competing_writes=0)
        result = summarize(rows)
        self.assertTrue(result["sufficient"])
        self.assertEqual(result["valid_policy_rows"], 35)
        self.assertEqual(result["counts"][POLICIES[2]]["valid"], 5)
        self.assertIn("missing_probe_p95", rows[2]["invalid_reasons"])
        self.assertIn("missing_competing_writes", rows[2]["invalid_reasons"])
        self.assertIsNone(rows[2]["probe_p95_ms"])
        self.assertAlmostEqual(result["paired_telemetry_effect"]["median_delta_probe_p95_ms"], 0.1)

    def test_insufficient_coverage_or_pairs_is_explicit(self):
        invalid = row("reference", 0, coverage_seconds={"cpu": 1, "block": 1, "probe": 1, "telemetry": 1})
        self.assertFalse(invalid["valid"])
        self.assertEqual(len(invalid["invalid_reasons"]), 4)
        result = summarize([invalid, row("stop50", 0, sample_windows=0)])
        self.assertFalse(result["sufficient"])
        self.assertEqual(result["valid_reference_pairs"], 0)
        self.assertEqual(result["paired_telemetry_effect"], {})


if __name__ == "__main__":
    unittest.main()
