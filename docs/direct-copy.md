# P2 · Direct directory copy lab

Run `cargo test --locked copy_lab` as an ordinary user on Linux with rsync
3.2.7 or compatible, /usr/bin/kill, Python 3 and a temporary filesystem
supporting sparse files, hard links and user xattrs. Only test builds contain
this helper. No CLI, service or Remote operation can invoke it.

Each fixture owns a private, stable tree with no mount aliases or concurrent
writers. The source and destination parent must be canonical directories.
Reject overlap and existing targets, then create one fresh destination.
A second run uses a different directory. There is no deletion or resume.

* Resolve the effective profile once. Check literal absolute selectors relative
  to the fixture root. Inspect included paths and their ancestors without
  following symlinks. A symlink leaf is copied as link text and may point
  outside the tree. Never follow it when inspecting the result.
* Open traversal to selected descendants, apply more specific rules first
  and otherwise exclude unless the root was selected. Prune .codex and
  declared alternative Codex homes. Only explicitly selected worktrees or
  individual top-level Markdown documents may pass through those boundaries.
  This is path selection. It cannot discover undeclared homes, secrets in
  documents or hard-link aliases under other names.
* Run one local rsync with whole files, one filesystem, modes, mtimes,
  links, hard links, ACLs, xattrs and sparse output. Hard-link tracking
  costs memory. Per-file --fsync adds latency but avoids flushing an entire
  shared filesystem in CI. No size walk, staging tree or checksum pass.
* Require successful exit, unchanged root identities, mandatory selector
  types and successful destination and parent directory sync. Return revision,
  device/inode pairs and exit status in memory. I/O errors, invalid input,
  nonzero exit or cancellation preclude success. Cancellation targets the
  dedicated process group and waits for the direct child. Treat any partial
  tree as incomplete. The fixture owner cleans up only its own scratch tree.

## Review evidence and boundaries

The [directory tests](../src/copy_lab/tests.rs) include an option-like
filename with spaces, a nested declared home inside a worktree, an optional
explicit Markdown file, a linked-worktree .git file and occupied targets
including a hard link to source data and a dangling symlink. Preserving the
.git file does not prove that its external object store was also selected.

A separate instrumented x86_64 run with rsync 3.2.7 counted one invocation
per fresh target for normal completion, cancellation during transfer and
injected EIO at each final directory sync. The cancelled child exited 20.
Neither sync failure produced Copied. Repeating against the occupied target
started no new transfer. These are individual lab observations outside CI.

This guard applies to a destination path. A different fresh destination
can start another copy. The helper has no persistent request index or
supervisor handoff. Required checks cover selector types, not every child.
The test checks mode and user xattrs. ACL transfer is requested but ACL
equivalence and ownership are not established. A hard link with a selected
name can still expose bytes also named under an excluded tree. Resolve
such aliases before using path selection as a confidentiality boundary.

## Before any real medium

Validate live mount topology, stable hardware identity and replacement,
space and inodes, ownership and privileged metadata, boot filesystem rules,
active database consistency and linked worktree dependencies. Measure
per-file sync against a dedicated filesystem flush. Prove worker quiescence,
flush each filesystem, unmount safely and publish a durable supervisor receipt
before reporting removal readiness. P2 does not attest those steps or power
loss recovery. Physical boot and functional restore checks remain separate
acceptance steps. An exhaustive data comparison is optional.

## P3a · Supervised fixture

Only the test harness connects the controller and rsync. The existing job
snapshot embeds an immutable request, the profile, declared Codex homes,
expiry, test scenario, directory and source and parent device/inode pairs.
The fixed source is `source`. The target is the bound parent plus `new`.
The plan digest binds the request to those inputs. The created directory's
actual identity is published before rsync starts. These are local fixture
identities under the stable-tree assumption, unsuitable for hotplug media.

Admission and phase changes use the same locked, synced publication and
history as the simulator. The worker claims only a fresh admission on the
same boot and checks expiry before preparation. Expiry limits starting work.
It does not interrupt an admitted transfer. Preparing precedes mkdir, Copying
precedes rsync and Closing precedes final checks and directory sync. A
successful fixture archives LabCopied with exit zero. Closed remains reserved
for media. Cancellation is cooperative. A failure or cancellation may leave
partial data. Do not retry after loss of custody or reuse the destination.
Reconcile by ID. No extra journal or inventory is created.

On disposable CI VMs only, the final step in each native test job uses the
existing transient command with a 30 second lab watchdog. Only manager
submission uses sudo. The worker runs as the ordinary runner UID. A synthetic
512 KiB file at 128 KiB/s makes the handoff observable. Check launch under
three seconds, a live transfer after return, cancellation or completion,
unit and cgroup collection and the reopened archived receipt. Sync failure
uses an injected EIO in the ordinary tests. This is not a power-loss test.


### P3a review evidence

A same-revision edit that pins an inherited value changes the bound plan
even when the effective rules are identical. The original admission remains
intact. Cancellation before claim prevents destination creation. In the
opposite ordering, a completed transfer followed by a lost acknowledgement
returns its archived result on retry. Late cancellation and delivery cannot
recreate the destination even if its original name becomes available again.
The receipt describes that past transfer, not current destination health.

The CI participant checks its real, effective, saved and filesystem UIDs
against the non-root fixture owner. While rsync is active, the controller
checks the stored destination identity against the actual directory and
checks its owner. Only the synthetic submission needs existing sudo access.
The P3a handoff fixture has no databases. See the separate [SQLite lab](sqlite.md).

### Future restore acceptance

Use the disposable linked-repository cases in
[Box PR #106](https://github.com/arthexis/gway-box/pull/106) as acceptance
criteria. This gate is outside P3a. Select a worktree and a Markdown file
inside an otherwise excluded Codex home. Keep operational history and
credentials excluded. Include a local commit, staged and unstaged edits,
and an untracked file. Exercise external Git metadata and an alternate
object store that supplies a required object.

Make the original tree and its external stores inaccessible before testing
the restored copy. Check the exact HEAD, object integrity, index, both
diffs, untracked bytes and the document. The negative control must fail
restore acceptance when required metadata or alternate objects are omitted,
even after rsync exits zero. A copied .git pointer alone is insufficient.
