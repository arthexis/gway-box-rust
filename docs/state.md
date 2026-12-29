# State and recovery flows

## P0 in memory

A Profile holds a device, revision, base template, overrides and local
rules. An absent override field inherits. See [P1a profile review](profiles.md) for merge and validation.
Receipt pairs RequestId with JobId. Intent adds device, profile revision,
plan digest, source and target fingerprints and boot ID. Job adds phase
and cancellation intent. These public values are data, not proof of
identity, durable launch, legal transitions or custody. Validate before
admission. Keep private paths and identifiers out of logs.

After proving worker loss, the pure decision covers all ten phases.

| Phase | Same boot without cancellation | Changed boot or cancellation |
| --- | --- | --- |
| Admitted, Inspecting | RecheckReadOnly | Reconcile |
| Preparing, Copying, Closing, Uncertain | Reconcile | Reconcile |
| Simulated, Closed, Failed, Cancelled | ReturnResult | ReturnResult |

ReturnResult preserves failure or cancellation too. No decision permits a
write. Tests cover both boot values and both flag values independently.

## P1b simulation

The existing administrator supplies a pinned intent. Derive the local
job ID from the first 16 bytes of SHA-256 of the exact request ID. The
ID is a lookup key, never a credential. Compare the full request and plan
on retry, retaining the original admission boot. The systemd adapter
reads the local boot ID. The caller must provide a stable, private local
directory with trusted contents and ancestors. The fixed adapter expects
root-owned /var/lib/gway-box-rust/simulation and /usr/libexec/gway-box.
Neither is installed here.

Under a short directory lock, write .pending, sync, rename to active.json
and sync the directory. Submit once outside the lock. Queued, Unconfirmed
and Existing describe the launch response only. On loss or timeout, query
the same ID. No retries submit another service. Never delete the private
directory or its records to clear an error. This simulation assumes intact
storage and does not protect against outside edits or removal.

The worker claims Admitted once by recording Inspecting and taking a
separate exclusive file lock. No manager calls occur under either lock.
Cancellation by ID fences a pending worker immediately or records a flag
for the running worker to consume before it finishes. There is no PID
signalling. The fixture can only finish as Simulated or Cancelled. Neither
means a medium exists. Archive terminal active.json by rename to the job
ID and sync again. A crash before archive leaves a terminal record that
a later admission can archive. Unit collection does not remove history.

Explicit reconcile refuses a held worker lock. For a missing read-only
simulation on the same boot it fences late delivery as Failed or Cancelled,
without restarting it. A changed boot or possible mutation leaves Uncertain
and blocks new work pending manual review. There is no automated override.
The launcher does not query systemd or infer success from service exit.

Tests use real temporary files, concurrent callers, a child process exit
and a fake manager. The command test inspects arguments without starting
a service. CI separately runs the [systemd laboratory](../src/supervisor/tests/systemd_lab.rs)
on disposable hosted Linux VMs.

### P1c transient service laboratory

Use only the ephemeral Linux jobs in the CI workflow. They require systemd
as PID 1, unified cgroups and the runner's existing noninteractive sudo.
The dedicated step selects the ignored harness test by exact name. An
ordinary cargo test run alone is insufficient. No installed worker, policy
changes, persistent units or storage devices are needed.

The test shares the transient command builder and supervisor. It substitutes
the test executable and a temporary working directory. Only the simulated
launcher receives CPU, memory and runtime limits. After the launcher exits
and is collected, inspect the live worker's MainPID, kernel cgroup path,
CPU and memory settings and systemd runtime limit. Both units share host
and system.slice constraints. The worker must be outside the launcher.
Release one worker normally. For the second, discard a successful queue
acknowledgement, retry the same ID and request cooperative cancellation.
Require both the worker unit and cgroup to disappear before reopening the
archived result. This does not test real Remote admission, power loss,
host reboot, or any media operation.

The synthetic launcher logs the time taken by start() before waiting for
the worker to reach Inspecting. This test-only rendezvous records MainPID
before launcher exit. The controller checks the same PID after collection.
It also reads the shared system.slice CPU and memory caps and requires
headroom above the artificial launcher limits. A local max value alone
cannot rule out inherited limits. Host capacity and contention still apply.

The initial hosted run [52441046157](https://github.com/arthexis/gway-box-rust/actions/runs/52441046157)
reported launcher service runtimes of 21 and 24 ms on x86_64 and 20 and
9 ms on ARM64 (normal and discarded acknowledgement). These are individual
service observations from before the rendezvous, not API latency estimates.
Both workers reported CPU and memory max and RuntimeMaxUSec infinity.
Neither case waited out the 15 s limit or killed a real Remote process.

On controller panic the test attempts bounded stops of just its two named
units. A hard kill can skip unwinding and leave temporary files until VM
disposal. Keep the test confined to disposable hosted runners. Do not
extrapolate cleanup after an abrupt controller loss from a successful run.

## P1b recovery evidence

A cancellation can finish before a positive queue acknowledgement. The
receipt still identifies the cancelled job. A late delivery cannot claim
a newer job. A retry across boots retains the original boot and checks
device, profile revision, plan digest and both fingerprints. A separate
process can request cancellation while worker custody prevents takeover.

The interrupted archive fixture starts with a complete terminal active
record and a partial private temporary file. A subsequent admission must
archive the old result first. This tests a filesystem layout after a cut,
without simulating a real power loss.

### Directory durability and regression coverage

In a separate Linux fault test a fake manager returned immediately. A
test-only linker wrapper returned EIO from directory fsync after rename
and on subsequent sync attempts. Reopening the same store gave these
observations in the first P1b implementation.

| Failed directory sync | Initial result | Reopened status and retry |
| --- | --- | --- |
| Admission | start returned EIO, zero manager calls | Admitted and Existing |
| Cancellation before archival | cancel returned EIO | Cancelled and Existing |

Rename makes the new name visible before durability is confirmed. Reads
and duplicate returns did not re-establish that boundary. Keep the job
fenced and surface uncertainty or an error until persistence is established.
Never submit again to repair a missing acknowledgement. A failure syncing
the archive rename is distinct when terminal active state was already synced.

The supervisor now syncs the locked directory before every transaction,
including status, duplicate lookup, cancellation and worker claim. The
payload file was synced before rename. The additional directory barrier
confirms the currently visible names under the same lock. If it fails, the
operation returns the I/O error before reading, changing state or queueing.
A later successful barrier allows the visible record to be read. Admitted
still says nothing about submission. A duplicate never queues a worker.
Use explicit reconciliation for an abandoned reservation.

The Linux test compiles a test-only C shim and injects persistent EIO in
a child after the selected file and directory sync boundaries. It covers
admission, cancellation, archival, worker claim, completion and reconciliation.
A separate process without the fault checks recovery. The extra sync costs
one directory barrier per supervisor transaction, never one per payload
file. This assumes a functioning local filesystem with intact, previously
synced file contents. It does not prove power-loss survival, repair lost
writes or establish storage health after a real device failure.

## Planned sequence

```mermaid
sequenceDiagram
    participant R as Remote
    participant L as Launcher
    participant S as systemd
    participant W as Box worker
    participant D as Private record
    R->>L: Authorized request
    L->>D: Reserve or look up request under lock
    alt New job
        L->>S: Start transient service
        S->>W: Execute fixed worker with job ID
        S-->>L: Queue acknowledgement or ambiguity
    else Duplicate
        D-->>L: Existing job or mismatched request error
    end
    L-->>R: Correlation and launch status or error
    Note over W,D: Independent of Remote lifetime
    W->>D: Acquire custody and persist Preparing before mutation
    W->>W: Copy, sync and unmount both volumes
    W->>D: Commit outcome before reporting removal
```

The worker can run before the launcher replies. A late acknowledgement
must never overwrite a newer phase. Separate the short record lock from
writer exclusion. Use a bounded manager call and verify the effective
cgroup hierarchy, including ancestor limits. Never signal by PID alone.

## Future fault tests

Use fake manager, clock and storage. Interrupt before and after reservation,
exec, acquisition, first mutation, transfer, each sync and unmount, terminal
commit and reply. Assert one writer, no duplicate effects and no premature
removal. Unknown state permits observation only, without probing the medium.
Exercise PID reuse, stale invocation, lost replies, cancellation during
cleanup, reboot and collection. Then verify isolation with real systemd in
a disposable environment using directories only. Keep acceptance evidence
separate and tied to the tested generation and medium.

## P4b regular-file closure fixture

Run `cargo test --locked --lib image_close`. The synthetic worker receives an
already composed regular-file stand-in under a fixed private path. The P4a
test exercises partition and boot reference validation separately. Admission
pins the parent identity and target device, inode, length, modification
timestamp and first-sector digest in the existing manifest. This evidence
depends on a quiescent private directory and only samples the first sector.
A device and inode pair is local filesystem evidence.

Persist Closing under the existing writer. Check the opened regular file,
sync it, release its descriptor, sync its parent and recheck identity before
the terminal job update. LabImageClosed records this sequence in the
supervisor archive. Cancellation or an EIO before the terminal update
withholds the success receipt. A simulated worker loss during Closing leaves
reconciliation to the supervisor and blocks replay. The history describes
the job at closure time and remains available after a pathname changes.

The test observes sync errors and descriptor release through normal Rust
drop. Hardware identity, flush of real volumes, checked unmount, device
removal and physical boot remain future acceptance work.

A receipt-write fault after both payload barriers preserves the existing
Closing record. After the fault clears, reconciliation produces Uncertain
even when the image has been taken out of its original path. Duplicate
admission returns the original job and a worker cannot replay it. This
test blocks creation of the pending record before rename. The supervisor's
separate EIO tests cover failures at the later directory sync barriers.

## Operational audit export

An administrative caller can export an existing job with
`Supervisor::export_audit`. Select the destination through installation
configuration. Provision a directory owned by root and the existing
authorized operating group with mode 2750 and no POSIX ACL overrides.
Root-owned ancestors must exclude group and other writes. The group
comes from the directory. Operator accounts retain their existing group
membership. The private supervisor directory and its receipts stay 0700
and 0600 respectively.

The export includes the job ID, device, profile revision, admitted plan digest,
media fingerprints, phase and cancellation state. It excludes request text
and the full private manifest. Each report is canonical JSON with a SHA-256
digest of the projection. Readers can use `AuditPlan::decode` to verify
correlation and content. The digest detects accidental changes. File
ownership and directory permissions establish the publisher boundary.

The exporter resolves the directory without following symlinks, checks
the destination entry, writes an exclusive temporary file with mode 0600,
then sets mode 0640 and verifies ownership. It syncs the report, atomically
renames it relative to the held directory and syncs that directory. A
sync error propagates to the caller. After a rename, a failed directory
sync can leave a visible export with uncertain durability. Retry the
export by the same job ID using the supervisor record. Export never
queues work or changes private job state.

CI exercises permission checks with separate Unix identities on disposable
runners. Installation and selection of the report directory remain the
responsibility of the authorized administrative caller.

The report reflects the job at export time. Readers checking the digest
and job ID do not establish that the phase is still current. The
permission fixture also checks that the reader cannot open the report for
writing or create a new directory entry, and that an existing report
with a second hard link is rejected without changing its contents.

## P4c physical adapter contract in the synthetic lab

Run `cargo test --locked --lib media_close`. The closure routine uses
a medium fingerprint, an attachment identity and the two mount identities.
The adapter owns identity discovery and the binding for each operation.
An incomplete observation is an error. A later Linux implementation
must define the attachment identity and obtain authoritative mount and
holder state. A reused path or the same GWay device ID is insufficient.

Require the exact firmware and root mounts. Flush both, then unmount
firmware before root. Each adapter operation checks its bound attachment
and mount. A fresh final observation must show the same attachment, no
mounts and no other use. For Linux this requires ordinary unmount without
lazy or forced fallback. The first error carries its phase and stops the
sequence. After a partial unmount or uncertain observation, use the
existing reconciliation path.

The result is evidence for the terminal updater. A future worker may
return the archived removal result only after committing the receipt
with the existing supervisor writer. This increment exercises the
adapter contract with simulated observations and operations. The P4b
fixture separately covers durable receipt ordering and replay prevention.
Hardware identity, real flush and unmount, and physical boot remain open.

The lab also rejects missing or repeated mount identities at inspection.
An interruption reported by the adapter before the root unmount leaves
firmware detached and root attached. The routine returns the interrupted
stage without claiming closure. A future worker must connect authorized
cooperative cancellation and partial closure to the supervisor's receipt
and reconciliation. An interrupted call does not establish how much of a
real operation took effect.

## P4d supervised media closure fixture

The fixture entrypoint claims an already admitted job and checks the
digest binding the target fingerprint, attachment and mount IDs. It
commits Closing before calling the adapter. The writer stays held through
sync and unmount. A fresh confirmation runs in the terminal update
transaction. The existing archive stores LabMediaClosed and the bound
target with the ordered evidence. A recorded cancellation suppresses
that result. Cleanup already in progress can finish after cancellation.
A failed operation stops the sequence and records its stage. An
interrupted worker leaves Closing for reconciliation. Duplicate delivery
returns the terminal receipt or fails without repeating a partial close.

The Linux fixture operates on two tmpfs mounts it creates inside a
private mount namespace. It checks mount IDs and device numbers from
mountinfo and uses kernel syncfs and normal unmount. A held descriptor
exercises EBUSY. The private namespace serializes mount topology changes
and excludes unrelated processes from the fixture. A production adapter
must establish custody and observe other users and mounts across the
actual environment. The fixture's namespace and tmpfs identities do not
establish physical hardware identity. Loop-backed storage, hardware flush
and physical acceptance still require dedicated evidence.

Both native CI jobs require the kernel fixture. For local reproduction
run the ignored `copy_lab::media_close::linux::kernel_sync_and_unmount`
case in a new private mount namespace, with BOX_TEST_PARENT_MNT set to
the original namespace inode from `stat -Lc %i /proc/self/ns/mnt`.

## P4e loop-backed closure fixture

The image fixture creates a regular DOS-partitioned file with FAT32
firmware and ext4 root. A disposable Linux runner attaches the image
with partition discovery and verifies both filesystem types. The
Rust test mounts them inside a child private namespace. It uses the
same supervisor entrypoint and archive as the tmpfs fixture.

The loop adapter correlates the regular backing inode, size, kernel
disk sequence, partition device numbers and current mount IDs. It
checks sysfs for the expected backing file and zero offset and size
limit. The admitted target binds the backing fingerprint and disk
sequence to both mounts. A reused loop name with a new sequence or
a replaced backing pathname fails inspection. It flushes each filesystem
and uses ordinary unmount. Successful confirmation requires the same
attachment with the two mounts absent. After an EBUSY receipt, releasing
the descriptor and replaying the same job cannot retry the unmount.

The CI driver releases only the disposable loop attachment after checking
its identity. Run the driver on a disposable Linux VM with root and loop
access using `sudo python3 -E -s tests/fixtures/loop_close.py <test-harness>`.
The Rust fixture restricts its evidence to its private namespace and
cooperating test processes. Hardware serial and topology, competing
mount namespaces, device caches, hotplug and physical removal or boot
still require validation on separately authorized hardware.
