# One administrative request, one locally supervised job

P1b implements a local supervisor with an inert worker. The systemd
adapter is a library entry point for future integration with an authorized
Remote handler. There is no public launch command or deployment. See
[state and recovery flows](state.md) for the simulation boundary.

## Handoff

Remote authenticates and authorizes the administrative operation once.
The local launcher uses that existing execution path. No new account,
bootstrap, approval protocol, scheduler, timer or enable switch is needed.

1. Under a short node lock, look up the Remote request ID in private local
   job storage. Atomically create one record if absent. The request is the
   idempotency key. Bind a new opaque job ID to the device, source and target
   fingerprints, boot ID and pinned profile revision and plan digest.
   Reject inconsistent reuse. Return an existing job on a matching duplicate.
   Reject a different writer while an unresolved job holds custody.
2. Ask the system manager to create a transient **service** in system.slice
   outside the Remote subtree. Use a deterministic unit name built from the
   hex job ID. The intended systemd-run argument vector is equivalent to

   ```text
   systemd-run --system --no-block --unit=gway-box-sim-<hex>.service --slice=system.slice
     --service-type=exec --collect --property=Restart=no
     --property=KillMode=control-group -- /usr/libexec/gway-box simulate-worker <hex>
   ```

   Use a fixed executable and separate arguments. No shell, scope, --wait,
   forwarded credentials, inherited pipes, dependency on the Remote unit,
   or inherited Remote limits. The five-second timeout covers only the
   manager client. Queued means the manager accepted submission. Exec and
   worker completion may still fail.
   The worker acquires exclusive ownership before any operation. Never wait
   for that acquisition while holding the launcher lock.
3. Return request ID, job ID and launch status immediately and end the
   Remote call. An ambiguous manager response leaves an admitted job to
   reconcile by ID. Never spawn another worker on transport retry.
   Acknowledgement covers queueing only. Query the same record if the
   response was lost or the unit already disappeared.

Restart=no prevents an unconditional replay. P1b never resubmits a
reserved job. Explicit reconciliation can fence a queued worker before it
claims custody, even if the manager later acknowledges the launch. A future
restart needs a proven read-only boundary. A host reboot requires explicit
reconciliation of unfinished jobs. The transient unit alone cannot resume them.

Remote's execution timeout, CPU quota and memory budget end with the launcher.
Do not propagate them to the job. Honor actual admission restrictions and
explicit cancellation. Use one streaming writer with bounded buffers. Measure
host contention before tuning Nice or IOWeight. Keep normal system-wide
resource protections. Progress and stall detection belong to Box.

The [P1c laboratory](state.md#p1c-transient-service-laboratory) runs
transient services on disposable CI hosts. The synthetic launcher exits
normally. Its sibling worker remains active until release or cancellation.
Before integration, separately verify real Remote termination and its
actual slice hierarchy, including any shared ancestor limits. Exercise
failed units too. The client timeout does not bound directory lock waits
or filesystem I/O.

## Minimal durable state

Keep one private record per request with job identity,
phase, cancellation flag and terminal outcome. Store a worker invocation ID
when available. Publish complete replacements with file sync, atomic rename
and directory sync under the same node lock. Keep records outside unit
lifetime and outside the backup payload. Remote retains its own receipt.
Status returns the last recorded state by ID. It cannot prove liveness.
Never infer success from a missing PID, absent unit or a card marker alone.

Future media cancellation via the same administrative path records intent under lock,
then signals only the matching worker invocation. The worker stops child
processes, restores paused writers, flushes and unmounts owned filesystems,
then records cancellation if cleanup is certain. Recheck cancellation at
each write boundary. A committed terminal result wins a late cancel.
Failed and cancelled mean known outcomes. Unknown cleanup is uncertain.
Collection of inactive units must leave the record available.

| Observation after exclusive worker-loss check | Permitted next step |
| --- | --- |
| Worker still running or manager state unknown | Observe or reconcile, never restart |
| Same boot, admitted or inspecting | Explicit recovery of the same job may repeat read-only checks after cancellation, identity and authorization checks |
| Preparing, copying, closing or uncertain | Manual reconciliation only, preserve custody and block any new write |
| Host boot changed | Transient unit is gone. Reconcile unfinished jobs explicitly. No boot-time worker |
| Durable simulated, closed, failed or cancelled | Return existing result. Retry receipt delivery only |

Persist preparing **before** first possible mutation, including formatting.
Missing or malformed state is not permission to write. Resolve ambiguous
work manually. A fresh destructive attempt requires a new request after
reconciliation. Do not automatically replay a backup or assume the prior
medium is still attached.

## Selection and copy

Keep one private profile per device. Merge the embedded previous template,
explicit owner overrides and incoming template by stable resource ID and
field. Inherit only unset fields. Preserve explicit equal-value choices and
local additions. Flag divergent edits, deleted overridden keys, broadened
paths and dependency conflicts. Review the delta and atomically advance the
revision only on resolution. An active request pins its previous selection.

Inspect mount ancestry, protected sources, capacity, firmware and known
mutable roots. Reject ambiguous media or substitution. Defer if mutable
coverage cannot be established. Prune ephemeral session history, credentials
and caches before discovery. Preserve selected documents and worktrees
including their common Git storage. Never follow excluded link targets.

Use local rsync directly for ext4 and a separate FAT transfer. Avoid whole
tree staging and unconditional checksum passes. A closed SQLite database
needs guaranteed writer exclusion for flat copy. Otherwise use the online
backup API with bounded contention handling. The [SQLite lab](sqlite.md) writes
directly into a fresh unpublished candidate and fails the entire job on error.
Fix only destination boot references. Require successful child exits, I/O,
flush, close and clean unmount before publishing Closed and safe removal.
Physical boot and functional restore tests separately establish acceptance.
Require syncfs and normal unmount on both volumes. Publish the local result
durably before signalling removal. Retry a lost notification by receipt.
Full integrity review is opt-in. Boot alone cannot establish data integrity.

## Transition

A later adapter can start a compatible Python command as the same independent
service only after its admission, cancellation, locking, deadlines and
receipts have been audited. Wrapping an existing command does not remove
internal deadlines. Cut over only while idle with a shared exclusion boundary,
one selected writer and rollback to its matching configuration. Do not move
or reparent an active process.

References: [systemd-run](https://manpages.debian.org/bookworm/systemd/systemd-run.1.en.html),
[systemd.service](https://manpages.debian.org/bookworm/systemd/systemd.service.5.en.html),
[SQLite backup](https://sqlite.org/backup.html).
