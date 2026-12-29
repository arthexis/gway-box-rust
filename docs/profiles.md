# Reviewing a device profile

P1a is a pure library. Store one private JSON snapshot per device in the
future caller. No database, service, disk operation or automatic refresh
is involved. Do not check operational profiles into the repository.

## Synthetic example

Load [the device](../examples/profile.json) with `Profile::from_json`.
Decode [the next template](../examples/template-v2.json) with
`serde_json::from_slice::<Template>`. Use `profile.review(next)` before
applying. The template version is a canonical decimal u64 string.
Reject a downgrade or different contents under the same version.

| ID | Three-way decision for revision 7 |
| --- | --- |
| data | Inherit the changed path. |
| drafts | Remain excluded. The explicit exclusion matched version 1 and overrides the new default. |
| notes | Both sides moved the path. Resolve ScopeChanged explicitly. Keeping the owner preserves the path and leaves selection inherited. |
| manuals | Keep the device-only rule. |

Review `incoming()` for changes to defaults and `conflicts()` for blocked
IDs. Resolve only against this review. `UseTemplate` explicitly retires
the conflicting owner rule. `KeepOwner` retains the old effective values,
promoting a removed override to a local rule. A new required inclusion
cannot be excluded. A template taking a local ID requires explicit
replacement or a separate local rename and fresh review. Never infer an
ID change from a matching path.

Inspect `changes()` for the ordered effective delta. After keeping notes,
only data changes. A version update can have an empty effective delta.
`apply(&mut profile)` checks the original snapshot, including device and
revision, and refuses unresolved conflicts. The example advances to 8.
Serialize with `to_json()`. Replaying version 2 leaves revision and
serialized bytes unchanged. See [the executable cases](../tests/profile.rs).

## Migration and limits

Without a trustworthy historical template, record the observed rules as
a synthetic version 0 and pin every observed selection and path in the
overrides. Treat 0 as unknown provenance during import. Compare against
the first trusted template in shadow mode. Resolve changed scope and
missing IDs before adopting. Keep the original export for rollback.

Rules describe absolute, lexical Linux paths. Reject duplicate resource
IDs within a map, duplicate effective paths and inconsistent required
selections. Nested paths are distinct selectors. This is not evidence of
filesystem coverage, resolved symlinks or safe copy filters. Those checks
belong to the later planner. A durable caller must hold its own lock,
reload the current profile before apply and publish atomically. An active
job keeps its original revision.
