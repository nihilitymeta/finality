# Native computer-block fixture (development only)

This is a fixed, read-only volume wiring fixture, not a player-programmable
computer. Build `horizon-game` with `--features dev-computer-fixture`.

With the server **stopped**, a developer provisions a fresh volume in an existing,
trusted world directory (the argument is an administrative host path, never a
player input):

```sh
cargo run -p finality-vfs --example provision_dev_computer -- /path/to/world
```

The tool prints its random opaque ID after saving `/hello.txt` with fixed text.
Start the game/server with `FINALITY_DEV_COMPUTER_VOLUME` set to that ID. Its
`server_started` hook opens one world-scoped `VolumeStore` using `world_dir`,
validates the chosen volume, and releases the store in `server_stopped` (including
failed teardown). Missing or invalid configuration disables the fixture. Restart
with the same ID to read the same volume; the server never provisions one.

Give yourself `finality_lua:dev_computer` and place it **as an item**. The item
placement hook attaches the configured ID only if there is no preexisting
attachment; malformed or existing attachments are not replaced. `/setblock` is
not an initialization path. On the first tick per location per server open the
block entity reads its attachment, requires it to match the configured ID, loads
the existing store, and logs `/hello.txt` under `[dev computer]`. An unavailable,
missing, corrupt, or mismatching reference reports an error; it is not recreated.
Retry after a failure by replacing the block as an item or reopening the world.

The runtime only reads volume data; it has no UI, untrusted worker, player-supplied
volume IDs or paths, or volume deletion. The provisioning tool is deliberately a
separate developer-only write step. Attachment copying is not an authorization
mechanism, and this fixture makes no crash-atomicity guarantee between block data
and the volume store. Volumes are not deleted when blocks are removed.
