# Performance baseline and pressure measurements

The successful Box Python field run took **1 h 33 min 43 s** and wrote
**45.91 GB physically**. Root rsync took **72 min 27 s**, including
**28 min 51 s** of pressure pauses (39.8% of the root phase).
Destination classification took **6 min 8 s** and SQLite capture took
**2 min 26 s**. The preflight validated **305/305** SQLite families,
including **22** previously blocked by SQLite compatibility. The pause
time is part of the root-copy time. Synthetic storage and runner data
provide laboratory comparisons. A field comparison requires an
authorized run with comparable hardware, workload and data selection.

## Observe a sample

Run `gway-box pressure-sample --window-ms 1000 --psi`. To observe known
block devices, supply `--source /absolute/device` or
`--destination /absolute/device`. With neither supplied the command
observes CPU and optional IO PSI only. It reads procfs and sysfs and
writes one JSON record to stdout. The command does not open block nodes,
persist samples or act on the comparisons.

CPU busy and iowait use per-logical-CPU tick deltas. Busy excludes idle
and iowait. Guest counters are already represented in user counts.
Regressed counters and zero-tick windows report unavailable percentages.
A changed logical CPU set rejects the window. Runnable and blocked counts
are end-of-window observations. For a supplied block device, the sampler
compares canonical path, device major and minor, sysfs directory identity
and diskseq where available. Device changes or counter regression reject
the sample. A null diskseq records that the kernel does not expose an
attachment sequence. The read-only identity is insufficient for custody.

Block busy divides time in IO by elapsed time. Mean queue depth divides
weighted IO time by elapsed time. Current queue depth is the in-flight
count at the end of the window. Read and write totals are kernel sectors
times 512 bytes. They count IO attributed to the sampled block device,
including unrelated work. They are neither payload bytes nor measurements
of flash write amplification. Avoid summing aliases or a partition and
its parent. Each block window reports its own duration. Optional IO PSI
uses kernel stall totals and is reported separately from threshold
comparisons.

Each sample evaluates iowait at 50, 70 and 75 percent with the same
remaining thresholds. Report every exceeded limit with observed value,
unit in its metric name where relevant, device role or CPU and limit.
The legacy reference uses a 1–3 s delta, samples every 15 s and applies
strict thresholds above 50% logical iowait, 95% busy, queue mean or
in-flight count 8, runnable tasks per CPU 3 and blocked tasks 6.
Its retry intervals are 1, 2, 4, 8 and 10 s without hysteresis.
A higher iowait threshold can remove one reason while block pressure
continues to exceed its limit. These comparisons make no scheduling
decision and preserve the existing behavior.

## Compare policies in a disposable environment

Run `python3 -E -s tests/fixtures/pressure_bench.py target/debug/gway-box`.
It copies the same 8 MiB payload with and without a fixed 4 MiB/s limit,
reports useful throughput, a synthetic read-latency probe and post-copy
content verification, and counts threshold hits on complete sample
windows during each transfer. Scratch storage and page cache dominate
small runs. An uncapped copy can complete before the first full window.

Next, collect the same samples during equivalent repeated runs with
controlled block and competing service load. Compare 50/70/75 on the
same traces before testing adaptive throughput and hysteresis on
separate runs. Keep the existing disk guards and compare useful
throughput, service latency, attributed read/write bytes and integrity.
A later worker integration should accumulate phase duration and
useful bytes, observed/threshold/causal pause events, pause and resume
duration, attributed device counters, peak SQLite staging, verification
and SQLite time. Keep that in memory during sampling and publish
summaries through the existing durable receipt. The current increment
exercises observations and a scratch benchmark. It does not implement
adaptive control or worker phase accounting.

For destination classification, compare a cached inventory plus
reinspection of new, changed or uncertain entries against a complete
scan over the same fixture. Preserve the complete scan as the reference
until the incremental result agrees, including newly introduced SQLite
families. SQLite capture is a smaller baseline cost than root pressure
and destination classification.

## Controlled trace and separate copy trials

Run `cargo test --locked --lib pressure::controlled -- --nocapture`.
The test feeds the sampler's existing threshold evaluator a fixed
12-window trace. It covers isolated iowait, isolated disk busy,
coincident iowait and disk pressure, a brief clear window, another
queue burst and sustained recovery. The trace values are injected
inputs, and the time scale is compressed to 10 ms per window.

| Iowait limit | Windows with any reason | Iowait-only windows |
| --- | ---: | ---: |
| 50% | 6/12 | 3 |
| 70% | 5/12 | 2 |
| 75% | 4/12 | 1 |

At the coincident peak, busy, mean queue and in-flight pressure still
trigger at 75%. Adjusting iowait cannot remove those stops.

The copy trial repeats that trace with identical 2.5 MiB payloads and
new destinations for each candidate. Its reference pauses on any
reason and resumes on the first clear sample. A second candidate
requires two clear windows to resume. The adaptive candidate also
reduces the chunk budget under isolated intermediate iowait in the
lab, and ramps back up after recovery. Disk limits and iowait above
75% stop the adaptive candidate. The stop/resume reference is a
simplified laboratory model of the legacy controller.

Every run validates identical output, counts useful bytes and paused
windows, syncs the file and times a scratch read probe. One isolated
x86_64 run measured 0.430 s and 23 paused windows for the simplified
reference, 0.607 s and 40 for hysteresis, and 0.743 s and 36 for the
adaptive candidate. The trace is fixed independently of the controller.
The copy uses fixed-size Rust reads and writes rather than rsync.
The probe reads warmed scratch data. These results exercise controller
behavior and provide no evidence of an improved field throughput or
service latency. A follow-up can use the read-only sampler to capture
actual contention on equivalent, disposable block workloads before
considering changes to worker policy.

## Live contention on a disposable Linux runner

Both native CI jobs run `tests/fixtures/pressure_vm.py` in a private
mount namespace. The harness builds the regular FAT32/ext4 image,
attaches it by loop, and mounts both synthetic partitions. It uses
seed 47841 for the shared 2 MiB payload and shuffled trial order. Each
trial creates fresh output and the same pressure workload. A worker
does short ext4 writes followed by fdatasync for 1.6 s. A CPU hashing
worker and a periodic reference read service share one logical CPU.
The reference probe includes scheduling delay from the requested time.

The harness evaluates all three thresholds for every live sample,
then reports the coincident reason sets and observed CPU, block and PSI
peaks for those windows. The
separate copy trials use an ungated laboratory reference, stop/resume
at 50/70/75, hysteresis and adaptive pacing. The adaptive lab budget
can shrink during moderate isolated iowait. Disk and other hard
reasons still stop it. Input pressure is observed through the installed
binary and the existing read-only sampler. The workload writes
ordinary files and uses chunk budgets, not rsync throttling.

Each trial reports payload bytes, copy and sync time, useful throughput,
source and destination block-sector deltas, reference service p50/p95,
and verification against the expected SHA-256 or the copied prefix
when time expires. Block deltas include competing writes and filesystem
overhead. They are physical IO at the virtual loop boundary. A guarded
trial may return incomplete after the bounded budget. The reference
must complete and exercise all workload paths for CI to pass.

This is one randomized order per runner, with filesystem cache and
host load left intact. The virtual loop does not model device caches or
flash write amplification. The field baseline remains authoritative for
the field environment. Repeated paired trials on comparable hardware
are required before changing policy.

## Replicated VM measurements

The short #21 run copied **2 MiB per trial**. Eleven of the twelve
trials had no pauses. ARM64 hysteresis saw three iowait crossings in
eight windows and paused in four windows. Block limits did not cross.
The service probe p95 across those trials ranged from 0.058 to 0.203 ms.
Destination loop writes ranged from 6.98 to 8.82 MB, including competing
writes and filesystem IO.

The manually dispatched **Replicated pressure benchmark** workflow runs
on both native architectures. Select 60, 90 or 120 seconds per trial.
Each runner performs six rotations of the six policies so every policy
occupies every position once. It adds a matched ungated reference
without telemetry adjacent to the sampled reference, alternating which
runs first. Both use the same workload and nominal pacing window. The CPU, block
and service loads use a shared deadline independent of copy progress or
pacing. Work stops at that deadline, with a bounded final sample and
file sync. A production copy remains outside this workflow.

A trial copies repeated 2 MiB epochs into a bounded output file. Each
complete epoch is synced and verified against the seed digest before
truncation. The final partial epoch is verified against its source
prefix. The report separates epoch sync and verification time, useful
bytes, loop sector deltas, probe latency, and sampling overhead.
Loop writes include the competing workload and filesystem overhead.
The competing payload bytes are recorded separately and are not
subtracted from device counters as a proxy for physical attribution.
Sampling overhead includes sampler child CPU time and elapsed time
beyond the observed counter window. The matched reference reports paired deltas for throughput and service
p95. These are estimates within the isolated lab and remain subject
to order and host variation. Each invalid trial retains its raw values
and rejection reasons. Missing load, missing service samples, and less
than 80% time coverage for any required load, probe or valid telemetry
window invalidate a long trial. To accept the campaign, require at least
five valid rows per policy and five valid matched pairs. The summary
reports the attempted and valid counts per policy and excludes invalid
rows from medians. Every runner exports the JSONL trials and summaries. Source cache eviction is advisory, and all IO budgets apply
only to synthetic files.

The ordinary PR checks keep the short six-policy fixture and add
a 1.5 s timed reference smoke with at least two verified epochs and
a matched run without telemetry.
To run the full mode in an authorized disposable VM, pass
`--seconds 60` to the same driver. The official field baseline remains
1 h 33 min 43 s with 45.91 GB physically written. Virtual loop results
cannot establish a field improvement or replace physical acceptance.

## Calibrate sustained block pressure before another campaign

Run the manual **Replicated pressure benchmark** with
`mode=calibration` on disposable Linux runners after review. It uses the
same image, reference copy, service probe, CPU competitor and 100 ms
sampler. Each rung lasts 15 seconds. One direct writer tests occupancy
with little concurrency. Twelve direct writers test queue depth.
Both use fresh scratch output and separate, preallocated 128 KiB ext4
regions with one synchronous operation per writer. Sweep aggregate
competitor caps of 16, 32 and 64 MiB/s. Cap each writer's operation
count independently. The hottest rung permits at most 960 MiB of
competitor payload per runner. The loop layer may split a write into
multiple kernel requests, so writer count is distinct from queue depth.

Compare the actual same-window JSON metrics. Busy crosses above 95%,
and queue crosses when weighted mean or observed in-flight depth
exceeds 8. Report busy without queue, queue without busy, overlap,
and iowait-only or iowait-with-block at 50/70/75%. A rung covers its
target only when at least 80% of its duration has valid telemetry and
each competing load and reference service also runs for at least
80%. Require at least two consecutive seconds of observed target
windows. Missing data breaks the sequence. The result includes the
longest runs, reason counts, measured peaks, service latency, useful
throughput, integrity and sector counters with competing payload recorded
separately.

Use the lowest cap with adequate coverage on a given runner in a later
replicated experiment. A successful smoke test or completed rung with
inadequate coverage leaves the pressure hypothesis unresolved. If no
rung reaches the target, report the limitation and evaluate a dedicated
Linux VM with controlled virtual storage latency before repeating
the campaign. The workflow keeps limits and policies unchanged.
It uses only disposable loop images and establishes no improvement
against the Python field baseline. The prior 60-second campaign and its
original artifacts are retained separately.
