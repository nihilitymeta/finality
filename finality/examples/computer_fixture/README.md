# Developer computer block (development only)

Not a programmable computer. A block owns a writable world volume that follows its item, and
right-clicking it opens a real shell, [dash](../../../crates/finality-ash/README.md), on that
volume. Run `crates/finality-ash/build-wasm.sh` once, build `horizon-game` with
`--features dev-computer-fixture`, and install
[`terminal_dev`](../terminal_dev) as `horizon-mods/finality_terminal_dev`, enabled in `horizon-mods.txt`.

```
/give @s finality_lua:dev_computer
```

Placing a blank computer creates a volume. Once per world open each placed computer adds one
to `/boots` in its volume and logs `[dev computer] <dimension> <pos>: volume <id> boots=<n>`.

Right-click a placed computer and type, for example, `echo hi > /note`, then `cat /note`. Up and
Down recall lines, Ctrl+C interrupts, `clear` empties the screen and `exit` closes the window.
Everyone using a computer shares its screen and session. Changed files are saved after each line.
At most 16 computers run a shell at once; one nobody uses is turned off to make room. It works within 8 blocks and stops
when the computer is broken. Any player who can reach the block can use it: there is no
ownership permission or rate limit.

## Lifecycle

- **Break (any path that drops loot, and creative players):** the server looks the volume up by dimension and position,
  detaches it, and drops the computer with the volume ID and a one-use ticket in `custom_data`.
- **Place:** the ticket is consumed and the same volume is bound with a new generation.
- **Copied items:** only the first placement gets the volume. Later copies place an inert block.

## Where the volume is lost from the game

The data stays in `<world>/finality-volumes`, but no block or item refers to it any more:

- `/setblock` over the block and `doTileDrops false` drop nothing.
- The dropped item despawns or burns.
- A crash or rollback between the ledger commit and the world save.

There is no recovery tool or garbage collection yet.

## Other limits

- Shell variables are lost when a computer is broken, turned off or the world closes.
- The item has no model (it shows as missing texture) and the block looks like oak planks.
- Vanilla dimensions only. At most 4096 volumes per world; 256 computers boot per world open.
- The shell runs on its own thread, but saving changed files (with fsync) is on the server thread.
  Breaking a computer or stopping the server waits for lines already typed.
- Tickets are visible to clients in item data. They are single use, not a permission check.
- A copied world copies its ledger and tickets. Rollback is not detected.
