"""Coverage accounting for the fixed-duration pressure experiment."""
from collections import Counter, defaultdict
from statistics import median

CONTROL = "reference-no-telemetry"
POLICIES = ("reference", "stop50", "stop70", "stop75", "hysteresis", "adaptive")
REPETITIONS = len(POLICIES)
MIN_VALID = 5
MIN_COVERAGE = 0.8


def trial_order(policies, repetition, paired=False):
    offset = repetition % len(policies)
    order = policies[offset:] + policies[:offset]
    if paired:
        # Keep the matched controls adjacent, alternating their order.
        order.insert(order.index("reference") + repetition % 2, CONTROL)
    return order


def validate_row(row):
    """Retain the original observations and attach explicit rejection reasons."""
    failures = []
    for key in ("cpu_hashes", "competing_writes", "probe_count"):
        if not row[key]:
            failures.append(f"missing_{key}")
    if row["probe_p95_ms"] is None:
        failures.append("missing_probe_p95")
    if row["policy"] in ("reference", CONTROL) and not row["complete"]:
        failures.append("no_verified_reference_epoch")
    if row["policy"] != CONTROL and not row["sample_windows"]:
        failures.append("missing_telemetry_samples")
    if row["policy"] == CONTROL and row["sample_windows"]:
        failures.append("unexpected_control_telemetry")
    duration = row["duration_target_s"]
    if duration and duration >= 60:
        for name, span in row["coverage_seconds"].items():
            if name != "telemetry" or row["policy"] != CONTROL:
                if span < duration * MIN_COVERAGE:
                    failures.append(f"insufficient_{name}_coverage")
    row["invalid_reasons"] = failures
    row["valid"] = not failures
    return row


def summarize(rows):
    policies = (*POLICIES, CONTROL)
    grouped = defaultdict(list)
    invalid = defaultdict(Counter)
    for row in rows:
        if row["valid"]:
            grouped[row["policy"]].append(row)
        else:
            invalid[row["policy"]].update(row["invalid_reasons"])
    counts = {policy: {"valid": len(grouped[policy]), "attempted": sum(
        row["policy"] == policy for row in rows), "invalid_reasons": dict(invalid[policy])}
        for policy in policies}
    medians = {policy: {
        f"median_{key}": median(row[key] for row in grouped[policy])
        for key in ("useful_mib_per_second", "probe_p95_ms", "telemetry_child_cpu_s",
                    "telemetry_excess_wall_s")
    } for policy in policies if grouped[policy]}

    a = {row["repetition"]: row for row in grouped["reference"]}
    b = {row["repetition"]: row for row in grouped[CONTROL]}
    pairs = [(a[rep], b[rep]) for rep in sorted(a.keys() & b.keys())]
    paired = {f"median_delta_{key}": median(on[key] - off[key] for on, off in pairs)
              for key in ("useful_mib_per_second", "probe_p95_ms")} if pairs else {}
    valid = sum(len(grouped[policy]) for policy in POLICIES)
    enough = all(count["valid"] >= MIN_VALID for count in counts.values()) and len(pairs) >= MIN_VALID
    return {"counts": counts, "medians": medians, "valid_policy_rows": valid,
            "valid_reference_pairs": len(pairs), "paired_telemetry_effect": paired,
            "sufficient": enough}
