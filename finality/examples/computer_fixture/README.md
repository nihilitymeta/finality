# Native computer-block fixture (development only)

This is a wiring fixture, not a player-programmable computer or a production
security boundary. Build `horizon-game` with `--features dev-computer-fixture`.

With the server **stopped**, a developer provisions a fresh volume in an existing,
trusted world directory (the argument is an administrative host path, never a
player input):

```sh
cargo run -p finality-vfs --example provision_dev_computer -- /path/to/world
```

The tool creates a volume and writes `/hello.txt` with fixed text, then prints its
random opaque ID. Start the game/server with `FINALITY_DEV_COMPUTER_VOLUME` set
to that ID. On `server_started`, the fixture opens a `VolumeStore` using
`world_dir`, validates the configured volume, and caches `/hello.txt` only if it
is at most 256 bytes. The store reads a bounded snapshot of up to about 1 MiB at
startup; **no volume I/O occurs in block ticks**. An absent, corrupt or oversized
file disables the fixture for that world open; restart after correcting it. The
cached content is not refreshed or revalidated during the world open, so changes
or removal after startup are not detected until the next open.

Opening the store can create `finality-volumes/` and its `.lock` file and sync
directory metadata; it is not a filesystem-read-only operation. The runtime does
not create, save or delete volume snapshots. It holds the store's exclusive lock
until `server_stopped`, including teardown failure. The fixture uses one
process-global static, so it supports only one open world at a time, not concurrent
worlds or another process using the same store. Do not use it against a world
whose directory is not trusted.

Give yourself `finality_lua:dev_computer` and place it **as an item**. The item
placement hook writes the configured ID to the block entity attachment only if
there is no preexisting attachment; malformed or existing attachments are not
replaced. This attachment is saved with the block entity. `/setblock` is not an
initialization path. The tick checks the attachment against the configured ID
and logs the cached file. A per-position failure retries after 30 seconds, while a
successful check is cached for the rest of that world open; placing a computer
item again at that position resets the check. Lookup/attachment errors are logged
subject to the budget below. Successful checks do not continuously revalidate
attachment changes.

Tracking is capped at 4,096 positions per world open. Once full, untracked
positions fail closed; a single quota warning is emitted. Entries are not evicted
on ordinary removal or unload; restart the world to clear the quota. Per-block
success and error messages share a 256-message budget per world open, including
retries and placement failures; later block messages are suppressed. The quota
warning and startup errors are separate. Retry work still occurs when messages
are suppressed.

The fixture has no UI, untrusted worker, player-supplied volume IDs or paths, or
volume deletion. Attachment copying is not an authorization mechanism, and no
crash-atomicity guarantee is made between block data and the volume store. Volumes
are not deleted when blocks are removed.
