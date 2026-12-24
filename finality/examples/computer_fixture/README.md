# Developer computer block (development only)

A block that is a [small Unix-like computer](../../../crates/finality-computer/README.md) with a
shell, common tools, Vim and Luau. Its disk is a world volume that follows the block's item. To try it:

1. Run `crates/finality-computer/build-programs.sh` once.
2. Build `horizon-game` with `--features dev-computer-fixture`.
3. Install [`terminal_dev`](../terminal_dev) as `horizon-mods/finality_terminal_dev` and add
   `mod.finality_terminal_dev:true` to `horizon-mods.txt`.
4. `/give @s finality_lua:dev_computer`, place it and right-click it.

Keys: Up and Down recall lines, Ctrl+C interrupts, Ctrl+Alt+C ends a program that ignores it,
Ctrl+D ends input (`cat > file`), Ctrl+L empties the screen, the mouse wheel scrolls back, and pasted
lines run one by one. Escape goes to the program, not the game: F8 gives the keyboard back to the
game, and the × closes the window. `vim script.luau` edits a file.

One player at a time: others are told who is using it until that player closes the window or goes
more than 8 blocks away. Programs keep running without anyone at the computer, also in the
background (`luau monitor.luau &`). A computer turns on when first used and off when broken, when
the world closes, or, if it only waits at its prompt, to make room (64 may be on at once). Changed
files are saved at once at the prompt and every 2 seconds while programs run.

## Lifecycle

- **Break (any path that drops loot, and creative players):** the server looks the volume up by dimension and position,
  detaches it, and drops the computer with the volume ID and a one-use ticket in `custom_data`.
- **Place:** the ticket is consumed and the same volume is bound with a new generation.
- **Copied items:** only the first placement gets the volume. Later copies place a block without a
  disk, say so, and drop the copied item again.

## Where the volume is lost from the game

The data stays in `<world>/finality-volumes`, but no block or item refers to it any more:

- `/setblock` over the block and `doTileDrops false` drop nothing.
- The dropped item despawns or burns.
- A crash or rollback between the ledger commit and the world save.

There is no recovery tool or garbage collection yet.

## Other limits

- The item has no model (it shows as missing texture) and the block looks like oak planks.
- Vanilla dimensions only. At most 4096 volumes per world.
- Breaking a computer and closing the world wait until its disk is saved.
- A computer keeps running when its chunk unloads, and after `/setblock` replaced it.
- If the disk cannot be saved when a computer is broken, its last changes are lost (logged).
- There is no owner: anyone who can reach a free computer can use it.
- Tickets are visible to clients in item data. They are single use, not a permission check.
- A copied world copies its ledger and tickets. Rollback is not detected.
