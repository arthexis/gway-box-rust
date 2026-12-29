# State and recovery flows

## P0 in memory

A Profile holds a device, revision, base template, overrides and local
rules. An absent override field inherits. See [P1a profile review](profiles.md) for merge and validation.
Receipt pairs RequestId with JobId. Intent adds device, profile revision,
plan digest, source and target fingerprints and boot ID. Job adds phase
and cancellation intent. These public values are data, not proof of
identity, durable launch, legal transitions or custody. Validate before
admission. Keep private paths and identifiers out of logs.

After proving worker loss, the pure decision covers all nine phases.

| Phase | Same boot without cancellation | Changed boot or cancellation |
| --- | --- | --- |
| Admitted, Inspecting | RecheckReadOnly | Reconcile |
| Preparing, Copying, Closing, Uncertain | Reconcile | Reconcile |
| Closed, Failed, Cancelled | ReturnResult | ReturnResult |

ReturnResult preserves failure or cancellation too. No decision permits a
write. Tests cover both boot values and both flag values independently.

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
        S-->>L: Exec acknowledgement or ambiguity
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
