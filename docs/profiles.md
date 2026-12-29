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


## Review boundaries

The [profile tests](../tests/profile.rs) distinguish a change in defaults
from an effective change. When an incoming path converges on an owner pin,
keep the pin across a JSON round trip. Moving the path again requires review.
Removing a pin can leave the effective rules unchanged and still invalidate
a pending review. Compare the entire snapshot, including owner intent.

Removing an unpinned ID and introducing another at the same path yields
two changes. A path collision with a local rule can invalidate the combined
candidate even with an empty conflict list. Check the result of changes()
and apply(). Resolve collisions in the source inputs and review again.
Neither an error nor revision overflow should replace the current snapshot.

## P1a validation findings

The original probes now run in [profile validation tests](../tests/profile_validation.rs).
Construct device IDs with `DeviceId::try_from(String)`. Device and resource
IDs reject blank values and Unicode control characters. Profile, template,
rule and override records require objects. Selection values are strings.
Before replacement, apply() checks the current snapshot with effective()
because path equality alone can hide invalid syntax.

| Probe | Observed in the first P1a implementation | Expected boundary |
| --- | --- | --- |
| Embed a JSON NUL escape in the device or a consistently renamed resource ID | Accepted | Reject control characters in identifiers |
| Replace the drafts override object with `[null, "Include"]` | Accepted as an explicit inclusion | Require named fields in JSON objects |
| After creating a review, change the local path in memory to `/example/./manuals` | effective() rejects it but apply() replaces it | Reject an invalid current snapshot before replacement |

The last case uses a public in-memory value. The validated JSON loader
already rejects that path. A future caller must reload and validate while
holding the publication lock. The JSON contract has no timestamp field.
A required flag applies to the effective resource ID. If its path is
overridden, inspect the effective path before assuming default coverage.
