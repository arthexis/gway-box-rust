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

## Before any real medium

Validate live mount topology, stable hardware identity and replacement,
space and inodes, ownership and privileged metadata, boot filesystem rules,
active database consistency and linked worktree dependencies. Measure
per-file sync against a dedicated filesystem flush. Prove worker quiescence,
flush each filesystem, unmount safely and publish a durable supervisor receipt
before reporting removal readiness. P2 does not attest those steps or power
loss recovery. Physical boot and functional restore checks remain separate
acceptance steps. An exhaustive data comparison is optional.
