# Computer volume integration: first slice

> **Historical investigation.** The developer fixture now integrates a simpler design: a ledger looked up by block location. Current behavior and limits: [`computer_fixture/README.md`](../examples/computer_fixture/README.md).

This is a design and investigation, **not an implemented computer**. The
`finality-vfs` crate has a separate world-scoped volume store for bounded snapshots,
but it is not connected to a block entity or game lifecycle. The offline computer
example and developer terminal do not provide a block entity or durable volume.

## Available native API

* A native mod can register a block entity type for its block and attach a
  `BlockEntityPart` with `block_entity_part_with_state`. A codec-backed
  `BlockEntityPartState` is saved with the block entity, and its edits use the
  host's transaction machinery. A handle is not a persistent identity: it is
  stale after unload or replacement. See
  `crates/horizon-mod-vocab/src/block/part_state.rs`.
* `ConfigServerHost::world_dir` gives the open world's folder to native server
  mods, or `None` if none is open. It is not a wasm filesystem API. The volume
  directory can therefore live under a mod-owned folder in the world backup,
  not under a player's directory or a process-global directory.
* `block_entity_on_load` runs after saved data has been applied, on both sides,
  including new placement and each chunk reload. `on_chunk_unloaded` runs on
  both sides after the server chunk was saved, and does **not** run on world
  close. It is for releasing runtime resources, not saving chunk metadata.
  `server_stopping` precedes the final world-save attempt; `server_stopped`
  happens after storage is released, including on failure. None of these alone
  is a transactional commit across the chunk and external files.
* `block_entity_tick` runs server-side with a special placeholder; use the
  documented state API rather than assuming an ordinary lookup at its position
  works. An `Unchanged` tick avoids dirtying the chunk for a no-op.

## First implementable foundation

Build a **native test mod**, not a Luau API or player-program execution path.
Register a test block and real block entity. Keep only a version and opaque,
fixed-size volume reference in its saved attachment; never store the VFS snapshot
or file contents there. Bind it to a volume service rooted in `world_dir`.
The service should use `finality_vfs::Filesystem` snapshots, validate bounded
reads before decode, reject missing or corrupt referenced volumes rather than
silently resetting them, and keep all host paths derived from strictly validated
internal IDs (not virtual filenames or player input). No process or worker is
needed for this test.

The reference must be allocated by the service with collision-safe exclusive
creation, not derived from registry keys, block-entity handles, coordinates,
player IDs, or a counter that resets on restart. A reference is scoped to a
world, not globally unique by assumption. Even a valid reference is not proof of
ownership: copied NBT, structures, and restored backups can duplicate it. The
fixture must detect and refuse conflicting ownership until explicit clone/move
semantics exist; a second live block must not silently open or overwrite the
first block's data. A cache of *only loaded* blocks cannot establish global
uniqueness across unloaded chunks. Do not garbage-collect a volume just because
its block unloaded, moved, broke, or was not observed during one session.

Before implementing writable placement, settle a persistent ownership/index
protocol and publication ordering between the external volume/index and chunk
metadata. Crashes or failed saves can occur at every boundary, and two separate
stores cannot be made atomic merely by writing on shutdown. A conservative
first implementation can preserve orphaned data and fail closed on inconsistent
references; it must not claim crash-atomicity or delete data on errors. Define
copy, move, replacement, rollback, backup/restore, and explicit administrative
recovery before enabling destructive cleanup. Writes need a documented atomic
replacement and durability policy appropriate to supported platforms. The mod
must release loaded runtime state on unload and on all world-close/failure paths;
client instances must never open server files.

## Acceptance tests before calling this a real fixture

1. Exercise actual native registration, placement, save, unload, reload, and
   server restart with a temporary world, including the world directory missing
   and I/O/decode failures. Inspect saved block-entity attachment data to prove
   it contains bounded metadata/reference only, while a nontrivial file survives
   in the external volume. Verify no reset or truncation on failure.
2. Place two blocks and verify their distinct data, including after reloading
   them in the opposite order. Explicitly inject duplicate reference metadata,
   including an unloaded original, and verify fail-closed behavior without
   mutation; test independent worlds with identical reference bytes. Do not
   rely on numeric IDs or on their presumed correspondence across registries.
3. Exercise chunk unload and server close separately, stale handles, replacement
   and rollback, corrupt snapshots, oversized files, interrupted writes and failed
   chunk saves. Assert neither unload nor uncertain ownership deletes data.
4. Verify client load makes no host filesystem access; test repeated start/stop
   and failed open without a stale world-root cache. Include a live dedicated
   server smoke test in addition to fake-host unit tests.

Until these behaviors are exercised through the real game, an in-memory map or
an offline snapshot round trip is not evidence of block-entity persistence or
lifecycle correctness.
