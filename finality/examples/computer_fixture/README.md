# Developer computer block (development only)

Not a programmable computer. It tests that a block owns a writable world volume that follows
its item. Build `horizon-game` with `--features dev-computer-fixture`; no configuration is needed.

```
/give @s finality_lua:dev_computer
```

Placing a blank computer creates a volume. Once per world open each placed computer adds one
to `/boots` in its volume and logs `[dev computer] <dimension> <pos>: volume <id> boots=<n>`.

## Lifecycle

- **Break (any path that drops loot):** the server looks the volume up by dimension and position,
  detaches it, and drops the computer with the volume ID and a one-use ticket in `custom_data`.
- **Place:** the ticket is consumed and the same volume is bound with a new generation.
- **Copied items:** only the first placement gets the volume. Later copies place an inert block.

## Where the volume is lost from the game

The data stays in `<world>/finality-volumes`, but no block or item refers to it any more:

- Creative-mode breaking, `/setblock` over the block and `doTileDrops false` drop nothing.
- The dropped item despawns or burns.
- A crash or rollback between the ledger commit and the world save.

There is no recovery tool or garbage collection yet.

## Other limits

- Vanilla dimensions only. At most 4096 volumes per world; 256 computers boot per world open.
- Volume I/O and fsync run on the server thread.
- Tickets are visible to clients in item data. They are single use, not a permission check.
- A copied world copies its ledger and tickets. Rollback is not detected.
