# Epic — on-demand recovery with a local worker

- [ ] P0. Review the inert CLI, profile and job types, conservative loss
  decisions, locked native CI and absence of deployment effects.
- [ ] P1a. Three-way profile merge, pinned selection, explicit conflicts and
  synthetic migration examples. No implicit refresh during a job.
- [ ] P1b. Transient launcher, durable job status and cancellation. Test a
  generic rsync engine on temporary fixture directories only. End Remote
  during transfer and verify separate cgroup, unchanged job identity and
  continued progress. Exercise lost replies, duplicate requests, worker
  loss, host reboot, cancellation and final unit collection.
- [ ] P2. Independently review fixture evidence before authorizing any
  media work. Lab images first. Validate source exclusion, boot references,
  mutable consistency, I/O faults and cleanup. Measure request to removal.
- [ ] P3. Deliver idempotent deploy.sh and an Ansible playbook with pinned
  artifacts, atomic install and rollback. A second run must make no changes.
  Installation must never start a job. No fleet access from CI.
- [ ] P4. Separately authorized physical boot and functional restore trial.
  Preserve the previous accepted medium until the candidate passes.

Protect main with a pull request and current GitHub Actions checks named
`lint`, `test (linux-x86_64)` and `test (linux-arm64)`. Confirm the names
against the first live run. Review independently before merge.

## Migration evidence

Compare selections in shadow mode using synthetic exports. Keep old inputs
read-only. Without a trusted base, freeze observed choices and flag unknown
provenance. Exercise conflicts, a repeated import and a concurrent revision
change. Before switching writers, reconcile every pending attempt and prove
rollback with the previous binary and matching profile. Retain receipts.

## CI evidence

The three check names above match the initial PR run. Confirm required
checks against the active ruleset separately. Both Linux jobs check uname,
run locked tests, build release twice in different directories and compare
bytes. Lint runs on x86_64. These jobs establish neither target OS support
nor systemd isolation, physical recovery or cross-host reproducibility.
Keep publication disabled pending the licensing decision.
