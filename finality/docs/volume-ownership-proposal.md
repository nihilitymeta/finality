# Persistent volume ownership: proposal, not implemented

> **Historical investigation.** The developer fixture now integrates a simpler design: a ledger looked up by block location. Current behavior and limits: [`computer_fixture/README.md`](../examples/computer_fixture/README.md).

The existing `VolumeStore` is a locator and snapshot store, not an ownership
service. Its public `load` and `save` accept an ID without an owner. No computer
block integration exists. Do not expose writable volume access on the strength
of this proposal alone.

## Identity and invariant

For one exclusively locked world store, maintain a durable server-owned binding
`volume ID -> (dimension identity, integer block position, block-entity type,
placement generation)`. Dimension identity must be a stable world registry key,
not a runtime numeric ID; its actual availability and serialization through the
host API remain to be verified. The placement generation is an unguessable,
server-generated instance nonce stored in the attachment and in the binding.
The authoritative position and dimension come from the server's live context,
never from NBT or the client. The store itself supplies world scope: do not use
a world path as a portable identity. Access succeeds only when the complete
binding matches the current block and attachment. In particular, copying all NBT
to a different location fails even if the original chunk is unloaded. A copy
at the same position cannot be distinguished from restoring the same instance;
that ambiguity requires a policy decision, not an invented guarantee.

Bindings are immutable in the initial slice. Never bind an unknown ID merely
because it appears in NBT; never transfer, reuse, or delete a binding on unload,
block removal, failure, or absence from loaded chunks. An absent/corrupt index,
missing volume, mismatch, unsupported version, or unknown attachment fails
closed with no initialization or mutation. A genuinely new placement must be
identified by trusted server lifecycle, not by treating a missing reference in
arbitrary loaded NBT as proof of newness. Verify that the host actually exposes
such a distinction before implementing placement.

## Proposed publication protocol

Under one world-lifetime exclusive lock and a mutex covering authorization and
writes, allocate a fresh volume and generation with collision-safe creation.
Durably create the empty volume first, then durably insert its immutable binding
into a versioned index, then publish the reference and generation into the chunk
attachment. Index updates need a bounded, validated format, duplicate-key
rejection, and exclusive temp creation, file sync, atomic replacement, and parent
directory sync; a transactional database with equivalent documented guarantees
is an alternative. Serialize the complete authorization and volume operation:
a check followed by an unlocked raw `save` is insufficient. Raw ID-only store
APIs must not be available to untrusted integration paths.

A failure before publication leaves an orphan; preserve it. A chunk save
failure can also leave an orphan or a previous attachment; never infer permission
from an orphan. A crash after publication cannot make the index disappear under
the stated filesystem durability assumptions, because its durable commit
preceded publication. If any sync or rename result is uncertain, do not publish
or continue writes; fence the affected service and require restart/recovery and
successful durability establishment, not just a visible read. Never rewrite an
index based on a partial decode. Existing `VolumeStore::create` can leave an
incomplete file on error; retain it and allocate another ID rather than adopting
it. This ordering is not a transaction with chunk data and cannot guarantee
liveness or a consistent independently captured backup.

A restored old chunk can still match an extant binding for the same position and
generation, and a world/index restored from different times can lose writes or
revive old state. Detecting rollback requires a coordinated backup or a trusted
monotonic authority outside the rollback domain; the index alone cannot solve
it. Preserve mismatches for offline administrative investigation. Move, clone,
replacement, migration, deletion, and recovery authorization remain explicit
product decisions; this design neither enables nor defines them.

## Blocking verification and tests

* Confirm server-only lifecycle has authoritative stable dimension and position,
  distinguishes fresh placement from loaded malformed/legacy NBT, and can persist
  an attachment without a competing block replacement. If not, host API work is
  required before implementation.
* Unit and fault-injection tests at every create/write/sync/rename/publication
  boundary, including uncertain outcomes, repeated restart, corruption, duplicate
  index records, and simultaneous opens/writes. Assert no unauthorized mutation.
* Real-server tests: save/unload original, inject its full NBT at another
  position, load duplicate first and deny it while original remains usable;
  repeat across dimensions and independent worlds with identical ID bytes.
  Test client paths, block replacement, stale handles, failed chunk saves, and
  coordinated/partial restore. Include on-disk inspection and restart.
* Independently review the protocol and run the tests on supported filesystems;
  filesystem and hardware flush guarantees vary. Until then this is a design gap,
  not a crash-safety or access-control implementation.

## Host code investigation

* `LevelRef::dimension()` and `DimensionKey::id(host)` expose the dimension's
  name (`crates/horizon-mod-vocab/src/world/types.rs`); the latter delegates to
  `dimension_key_id` (`host/levels.rs`), implemented by the game's dimension ID
  table in `crates/horizon-client/src/game/modding/native_entity_refs.rs`. Use the
  name, not the token's numeric representation, and fail closed if unavailable.
  `block_entity_on_load` supplies the `level` and position on both sides; gate
  all service access on server side and a valid current instance.
* `level_world_uid(level)` is another server-side per-level identifier, but the
  implementation in `crates/horizon-client/src/game/modding/native_level_uid.rs`
  writes and hard-links its `uid.dat` without syncing file or directory. Its
  documented restart stability is not sufficient for this protocol's crash
  durability; do not rely on it as the sole binding identity without further
  durability work. A dimension key scopes identity within the locked world.
* `block_entity_on_load` intentionally covers both placement and reload; missing
  attachment data there cannot distinguish fresh from corrupt or copied data.
  `BlockPart::set_placed_by` is a server notice with level and position after
  stack block-entity data application, and `ItemPart::on_block_placed_by` is a
  narrower block-item-only server notice after setup. The former also fires for
  explicit `LevelRef::set_placed_by` and `PlayerRef::place_block`; the latter
  does not cover those paths. Neither notice establishes that incoming stack data
  is trustworthy, nor that every possible world edit/structure placement produces
  the notice. Nor does it establish atomicity with external files: its host writes
  may join an active transaction that can fail or roll back. Thus a restricted
  fixture could investigate allocating only in an explicitly supported placement
  path, but must deny copied/unknown attachments and account for failed host
  transactions. Broader placement semantics and on-load ordering still need
  real-engine tests; the hooks do not justify automatic allocation on load.

This investigation was static code inspection, not a test of runtime behavior.
