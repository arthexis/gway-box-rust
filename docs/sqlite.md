# P3b · SQLite capture in the directory lab

[Legacy regression](https://github.com/arthexis/gway-box/pull/203) on
SQLite 3.40.1 reproduced code 11 on two databases with a JSON CHECK.
The writable validator reported `unsafe use of json_valid()` under
`trusted_schema=OFF`. Read-only integrity checks and native backup passed.
The earlier receipt lacked a resource ID, so the first failing resource
remains unknown. Reproduction establishes a compatibility failure mode.
It cannot establish the health of every previously discovered database.

## One capture per declared resource

The test manifest pins SQLite resource IDs. Resolve them against required
effective includes. Exclude the exact main file and its -wal, -shm and
-journal companions before broader rsync rules. A missing declaration
cannot be inferred from an extension. No inode census, implicit application
adapter or automatic selection of operational histories. Use opaque IDs
and keep the job private. Never publish raw SQLite diagnostics or paths.

Use a cooperating private fixture on local storage with stable pathnames,
no mount aliases and no competing directory edits. Reject linked databases
and linked sidecars. A read-only SQLite connection still takes locks and may
update WAL shared memory. Do not apply this lab to a live installation or
to a source requiring zero filesystem writes. A hot journal requiring
recovery must fail closed. Future recovery belongs on a consistent private
snapshot. Copying a changing DB and WAL independently is unsafe.

Pin a read transaction with a schema read. The native Online Backup API
copies 64 pages per step into a new 0600 file. Check cancellation between
steps and stop on contention after the bounded SQLite busy handler.
A WAL writer can commit during backup. Its later commit is outside this
snapshot. Long snapshots can retain WAL pages or delay rollback-mode
writers. Different databases have separate consistency points.

Keep trusted schema off throughout. Only the destination backup handle is
writable. Close it, reject residual sidecars, reopen the private standalone
output read-only and immutable, compare snapshot metadata and sync file and
parent. At Reopen, require the original output inode and exactly the pinned
page count times page size in bytes. Use the read transaction for this
calculation because WAL may contain pages absent from the main file.
Compare page count, page size, schema object count and user_version. A
valid database without schema objects still has a nonempty first page. Never use immutable on the source. The schema test is intentionally
limited. Damage in unrelated data pages may escape detection. Full
integrity checks belong to explicit diagnostics and controlled tests.

The existing job archives the first capture failure with ID, phase and
reason. Treat unsafe functions and unsupported schema features separately
from engine-reported structural corruption. Classification is diagnostic
only. Every failure or cancellation withholds LabCopied, including a failed
second database after a successful first. Partial files remain in the
unpublished candidate. No resume, boot publication or removal indication.
Ownership, ACLs, cross-database consistency and media acceptance remain open.

## Reproduce

Run `cargo test --locked --lib sqlite -- --nocapture` with a system SQLite
development library and rsync. On Debian Bookworm with SQLite 3.40.1 the
writable negative control must reproduce code 11. Newer libraries may
accept the CHECK. All versions exercise the recorded diagnostic, the actual
read-only JSON CHECK, an interleaved WAL commit, full synthetic integrity
checks, page-one damage, contention, cancellation and selection boundaries.
The SQLite dependency is test-only.

[Online backup](https://sqlite.org/backup.html) ·
[WAL readers](https://sqlite.org/wal.html#read_only_databases) ·
[Trusted schema](https://sqlite.org/pragma.html#pragma_trusted_schema) ·
[Immutable URI](https://sqlite.org/uri.html#uriimmutable)

## Receipt and evidence limits

The immutable manifest identifies the online-backup method through the
SQLite ID list. Its enclosing job supplies the request, job ID and decision.
A missing or wrong-type required database fails at Inspect before destination
creation or rsync. Its issue retains the opaque resource ID without a path
or invented SQLite codes. A SQLite error records resource ID, linked runtime, stage, category and
primary and extended codes when available. StructuralSignal reports an
engine diagnostic, never independent confirmation of damage. The synthetic
page-one changes supply independent evidence for both damage controls.
A persistent policy restriction leaves validation unavailable. No category
permits omission or fallback. There is no archive-only mode or boot publisher
in this lab. Tests check Failed, archived correlation, sanitized error
fields, no ready marker and an untouched last-good sentinel. They cannot
certify a future boot publishing implementation.

A 60 second per-resource lab budget is sampled between backup steps.
Blocking filesystem calls can exceed it. The binding finalizes the backup
handle on drop without exposing the finish return value. Require DONE,
explicit successful connection closes and a fresh output check. Revisit
finish diagnostics and metadata restoration before production use.
The negative synthetic view registers a test-only function to prove it
remains blocked. Capture never registers functions or loads extensions.
