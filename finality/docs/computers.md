# Computers

The engine can run small Unix-like computers for mods. It adds no computer to the game: a mod declares a block of
its own as one with `horizon.computer`. Without such a mod nothing of this runs, and `/recover` does not exist.

| Part | Where |
| --- | --- |
| Shell, tools, Vim and Luau as sandboxed WebAssembly, with a terminal | [`crates/finality-computer`](../../crates/finality-computer/README.md) |
| Disks and who owns them | `crates/finality-vfs`, [`vfs-volumes.md`](vfs-volumes.md), [`virtual-filesystem.md`](virtual-filesystem.md) |
| Blocks, items, players, `/recover` and the script API | `crates/finality-lua/src/computer.rs` |
| Example mod | [`finality/examples/computer`](../examples/computer/README.md) |

The programs are not in the repository. Released builds have them (`finality-programs.yml`). If you build the game
yourself, run `crates/finality-computer/build-programs.sh` (Linux) first; otherwise computers only say that their
programs are missing.

## Adding one to a mod

1. Declare the block in `data/<mod>/horizon/block/<name>.json`, as for any block. Its item comes with it.
2. In `scripts/init.luau`, make a `horizon.ui` window whose canvas has `keyboard = true`, and draw `screen` in it.
3. Tell the engine:

```lua
horizon.computer("my_mod:computer", {
    window = win,
    cell = { 8, 16 },          -- a character's width and height
    inset = { 8, 34, 8, 8 },   -- space left, above, right and below
})
horizon.on("computer_use", function(player, screen) ... end, "my_mod:computer")    -- right-clicked: open the window
horizon.on("computer_screen", function(player, screen) ... end, "my_mod:computer") -- draw this from now on
horizon.on("computer_close", function(player) ... end, "my_mod:computer")          -- walked away, or it is gone
```

`cell` and `inset` tell the engine how many rows and columns fit. `screen.rows` lists rows of
`{ at, width, text, color?, background? }` in character cells and `screen.cursor` is `{ row, column }` or nil, counted
from 0. `screen.locked` and `screen.may_lock` tell about its lock; `horizon.computer_lock(player, locked)` changes it, for
example from a button. Keys, text, pastes and scrolling in the window go straight to the computer; scripts do not see them.

A mod can only declare its own blocks, and a new one needs a restart. The engine opens the computer on right-click,
moves its disk with the item, and drops that item instead of the block's loot. Pistons cannot move computers.

## Player scripts and safety

Whatever players run in a computer is WebAssembly in Wasmtime. It can use the computer's disk, terminal, clock and
random numbers, and nothing else: no files, processes or network of the server, no commands, no world, and no mod
scripts. The Luau in a computer is a separate one, compiled into the sandbox. Limits on memory, processes, disk and
processor time are in the [crate's README](../../crates/finality-computer/README.md#limits).

Only the server's operators decide which programs exist: players bring scripts, never WebAssembly.

What remains: bugs in Wasmtime itself or in the calls we give programs (`src/process.rs`, `src/kernel.rs`), and time
limits that are accounting rather than hard guarantees. Placing, opening or breaking a computer can also wait for
another computer's disk to be written, normally a few milliseconds.

One player at a time: others are told who is using it until that player closes the window or goes
more than 8 blocks away. Programs keep running without anyone at the computer, also in the
background (`luau monitor.luau &`). A computer turns on when first used and off when broken, when
the world closes, or, if it only waits at its prompt, to make room (64 may be on at once). Changed
files are saved at once at the prompt and every 2 seconds while programs run.

## Locks

Anyone who can reach a free computer can use it, unless it is locked. The player who placed it can lock and unlock it
while using it. A locked computer opens only for them and for operators (permission level 4), who can also unlock it.

- The lock stays with the disk: if someone else breaks a locked computer and places it, it is still locked for them.
  Copies made by `/recover` are locked too.
- An unlocked computer belongs to whoever placed it last. One placed by no player, or before there were locks, cannot
  be locked: break it and place it again.
- A lock does not protect the block: anyone can break it and take the item. And whoever can read the server's files
  can read the disks.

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

## Getting a lost disk back: `/recover`

A server command for permission level 4 (single player: with commands allowed).

- `/recover` or `/recover list [page]` lists the disks that seem lost, latest saved first, with the names
  at their top. Disks in use and empty ones are left out.
- `/recover delete <id>` says what is on a lost disk, and `/recover delete <id> confirm` deletes it for good. If an
  item with that disk still exists, a computer placed from it has no disk.
- `/recover <id>` gives you a computer with that disk; the start of the ID is enough. Use
  `/execute as <player> run recover <id>` to give it to someone else.

If the disk's computer is gone from its place, you get the disk itself, as if you had broken the computer.
Otherwise you get a copy and the original stays as it is and listed: nobody can tell whether a missing item
burned or lies in a chest, and a place whose chunk is not loaded cannot be checked. A disk in use is refused.
Deleting also refuses a disk whose place is not loaded: go there first.

Nothing is deleted on its own, and copies count towards the 4096 disks of a world. Empty lost disks are not listed
but count too.

## Other limits

- At most 4096 volumes per world.
- Dimensions are known by name: if a mod renames one, the computers in it lose their disks (`/recover` has them).
- Breaking a computer and closing the world wait until its disk is saved.
- A computer keeps running when its chunk unloads, and after `/setblock` replaced it.
- If the disk cannot be saved when a computer is broken, its last changes are lost (logged).
- Tickets are visible to clients in item data. They are single use, not a permission check.
- A copied world copies its ledger and tickets. Rollback is not detected.
