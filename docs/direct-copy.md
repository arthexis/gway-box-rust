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

### P3c · Linked Git restore acceptance

Run `cargo test --locked --lib git_restore` with Git and rsync. The
[linked-repository scenario](https://github.com/arthexis/gway-box/pull/106)
uses a quiet synthetic worktree under an excluded Codex home, an explicitly
selected document, a shared Git directory outside that home and a separate
object pool. Select each required tree explicitly in the effective profile.
A Git pointer never grants permission to include a new path. Review common
metadata and object stores for other projects, private configuration and
unrelated objects before any wider use.

The test makes one ordinary transfer per candidate and removes the synthetic
source before checking any restored tree. Each candidate takes the same
absolute path, as on a restored root with unchanged paths. Git runs only on
the known fixtures with hooks disabled, an isolated configuration and local
file transport. The ordinary copy path invokes no Git commands.

| Candidate after successful rsync | Restore check |
| --- | --- |
| Worktree and pool without common metadata | HEAD lookup fails |
| Worktree and common metadata without pool | HEAD matches but the parent commit and full fsck fail |
| Complete history without the linked worktree index | HEAD and full fsck pass, but the staged version is unavailable and the index differs |
| All three and the document, including the index | Full fsck, parent commit, HEAD, worktree list, staged index, both diffs, working files, untracked bytes, mode, symlink and document match |

The full object scan belongs only to this restore test. Operational Codex
credentials and history stay excluded in every candidate. This fixture
covers the linked worktree, not the main checkout's working files.
Relocation, active writers, submodules, LFS and arbitrary alternate chains
remain untested. LabCopied continues to describe transfer alone.

Both native CI jobs also run the named POSIX access ACL fixture separately
as the runner user. On a Linux temporary filesystem supporting POSIX ACLs,
run `cargo test --locked --lib copy_lab::tests::named_acl_round_trip -- --ignored --exact`.
The fixture compares the complete access ACL, including a named entry for
the current UID, a group entry with zero rights and a read mask. It proves
preservation beyond mode bits. Other owners, default ACL inheritance and
privileged metadata remain separate acceptance work.

### P3d · Publication of a two-part directory fixture

Run `cargo test --locked --lib supervised::candidate`. The optional layout
pins two small, nonempty synthetic files under separate system and firmware
directories. Each is limited to 4096 bytes. The existing plan digest binds
their contents, UID, GID and permission bits to the request. The system
fixture requires owner execute permission. This exercises a single user's
metadata and has no cross-owner restoration capability.

Use the ordinary one-pass copy into a fresh directory. During Closing,
check the destination identity and both files against the plan. Reject
links and missing, changed or oversized components. Sync the two component
directories in addition to the existing file and destination syncs. The
same supervisor writer publishes the result under the cancellation lock.

| Evidence | Meaning |
| --- | --- |
| LabCopied | Ordinary transfer finished without a composition claim |
| LabPublished | The existing durable job receipt records successful composition of both synthetic components |
| Successful check by job ID | The bound candidate root and both components still match at inspection time |

Publication here means a local receipt, with no second pointer, promotion
of a previous generation or boot marker. A failed attempt cannot overwrite
an occupied destination. Later mutation can invalidate the current check
while the historical receipt remains unchanged. These checks cover only the
two named files in a private, quiescent fixture. There is no partition,
FAT or boot reference handling, unmount, removal signal or physical test.

The negative ownership controls vary the expected UID and GID separately
in a newly bound plan without changing any account or file ownership.
A mismatch fails publication. The sync fault checks the recorded I/O
error at the transfer barrier. It does not simulate power loss.
Rechecking an archived result requires no source tree. An extra hard link
invalidates the current check even with identical bytes and permissions.
Removing that link restores a successful check without republishing.
Destination identity here is the pair of device and inode numbers under
quiescent custody. This does not establish permanent media identity or
protect against concurrent path changes or inode reuse.

### P4a · Partition layout and image references

Run `python3 -I tests/fixtures/image_layout.py` with util-linux `sfdisk`
and `blkid`, mtools and e2fsprogs. The test composes an 81 MiB regular
file in a private temporary directory. Its DOS partition table uses 512-byte
sectors, a 64 MiB FAT32 firmware partition aligned at 1 MiB and a 16 MiB
ext4 root partition. The sizes and disk signature are fixed fixture values.
Production sizes and unique disk signatures require separate decisions.

Generate `cmdline.txt` and `/etc/fstab` using the DOS disk signature
and partition numbers. Place the firmware configuration on FAT32 and
the mount table on ext4. After composition and file sync, read the
partition table and both filesystems back from the assembled image. Check
filesystem signatures and both references, then sync the enclosing
directory before returning the in-memory fixture result. Normal writes
use exclusive image creation. Test controls cover occupied paths, a
different inode, truncation, signature changes, stale references and
injected file or directory sync failure. Reading both slices back is a
test-only expense.

All operations use regular files in the fixture. The identity check
uses device, inode and size within the private directory. Future media
work requires stable hardware identity, mount topology and replacement
checks, filesystem flush, clean unmount and a durable supervisor receipt.
The fixture contains synthetic configuration files only. Physical boot
and functional restore remain separate acceptance gates.

The bounds control extends the ext4 partition one sector past the end of
the regular file without enlarging it. The verifier rejects the DOS table
before reading either slice. A separate control replaces only the fstab
mount reference inside the composed ext4 slice, leaving cmdline.txt intact.
Image verification also rejects symlinks and hard-linked files.
